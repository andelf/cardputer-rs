use core::cell::RefCell;
use core::fmt::Write;

use embassy_executor::Spawner;
use esp_hal::{
    Async,
    dma::DmaRxBuf,
    uart::RxError,
    uart::uhci::{Uhci, UhciRx},
};
use heapless::String;

const NMEA_LINE_CAPACITY: usize = 128;
const RAW_LINE_CAPACITY: usize = 48;

static GPS_STATE: critical_section::Mutex<RefCell<GpsSnapshot>> =
    critical_section::Mutex::new(RefCell::new(GpsSnapshot::new()));

#[derive(Clone)]
pub struct GpsSnapshot {
    pub sentence_kind: String<8>,
    pub status: String<24>,
    pub fix_quality: String<16>,
    pub fix_type: String<8>,
    pub hdop: String<12>,
    pub utc_time: String<16>,
    pub satellites: String<8>,
    pub altitude: String<20>,
    pub speed: String<16>,
    pub course: String<16>,
    pub date: String<16>,
    pub latitude: String<24>,
    pub longitude: String<24>,
    pub raw_line: String<RAW_LINE_CAPACITY>,
    pub last_error: Option<RxError>,
    pub overflow_count: u32,
    pub sentence_count: u32,
    pub sequence: u32,
}

#[derive(Clone, Copy)]
pub struct GpsHandle;

impl GpsSnapshot {
    pub const fn new() -> Self {
        Self {
            sentence_kind: String::new(),
            status: String::new(),
            fix_quality: String::new(),
            fix_type: String::new(),
            hdop: String::new(),
            utc_time: String::new(),
            satellites: String::new(),
            altitude: String::new(),
            speed: String::new(),
            course: String::new(),
            date: String::new(),
            latitude: String::new(),
            longitude: String::new(),
            raw_line: String::new(),
            last_error: None,
            overflow_count: 0,
            sentence_count: 0,
            sequence: 0,
        }
    }
}

impl GpsHandle {
    pub fn snapshot(&self) -> GpsSnapshot {
        critical_section::with(|cs| GPS_STATE.borrow_ref(cs).clone())
    }
}

pub fn spawn_uhci_service(
    spawner: &Spawner,
    uhci: Uhci<'static, Async>,
    dma_rx: DmaRxBuf,
) -> GpsHandle {
    let (uhci_rx, _uhci_tx) = uhci.split();
    spawner
        .spawn(gps_uhci_task(uhci_rx, dma_rx))
        .expect("failed to spawn GPS UHCI service task");
    GpsHandle
}

#[embassy_executor::task]
async fn gps_uhci_task(mut uhci_rx: UhciRx<'static, Async>, mut dma_rx: DmaRxBuf) {
    let mut nmea_line = String::<NMEA_LINE_CAPACITY>::new();
    let mut parsed = GpsSnapshot::new();

    loop {
        dma_rx.set_length(dma_rx.capacity());
        let mut transfer = match uhci_rx.read(dma_rx) {
            Ok(transfer) => transfer,
            Err((err, rx, buf)) => {
                uhci_rx = rx;
                dma_rx = buf;
                parsed.last_error = Some(RxError::FifoOverflowed);
                parsed.overflow_count = parsed.overflow_count.wrapping_add(1);
                publish_snapshot(&mut parsed);
                let _ = err;
                continue;
            }
        };
        transfer.wait_for_done().await;
        let (result, rx, buf) = transfer.wait();
        uhci_rx = rx;
        dma_rx = buf;

        if result.is_err() {
            parsed.last_error = Some(RxError::FifoOverflowed);
            parsed.overflow_count = parsed.overflow_count.wrapping_add(1);
            publish_snapshot(&mut parsed);
            nmea_line.clear();
            continue;
        }

        let count = dma_rx.number_of_received_bytes();
        for &byte in &dma_rx.as_slice()[..count] {
            if let Some(line) = ingest_uart_byte(&mut nmea_line, byte) {
                apply_nmea_line(&mut parsed, line.as_str());
                parsed.sentence_count = parsed.sentence_count.wrapping_add(1);
                publish_snapshot(&mut parsed);
            }
        }
    }
}

fn publish_snapshot(snapshot: &mut GpsSnapshot) {
    snapshot.sequence = snapshot.sequence.wrapping_add(1);
    critical_section::with(|cs| {
        *GPS_STATE.borrow_ref_mut(cs) = snapshot.clone();
    });
}

fn ingest_uart_byte(
    line: &mut String<NMEA_LINE_CAPACITY>,
    byte: u8,
) -> Option<String<NMEA_LINE_CAPACITY>> {
    match byte {
        b'\r' => None,
        b'\n' => {
            if line.is_empty() {
                return None;
            }

            let complete = line.clone();
            line.clear();
            Some(complete)
        }
        _ => {
            if line.len() == line.capacity() {
                line.clear();
            }

            line.push(byte as char).ok();
            None
        }
    }
}

fn apply_nmea_line(state: &mut GpsSnapshot, line: &str) {
    if !line.starts_with('$') {
        return;
    }

    state.raw_line.clear();
    push_truncated(&mut state.raw_line, line);
    state.last_error = None;

    let mut fields = line.split(',');
    let sentence = fields.next().unwrap_or_default();
    let kind = sentence_kind(sentence);
    state.sentence_kind.clear();
    state.sentence_kind.push_str(kind).ok();

    match kind {
        "GGA" => {
            let utc = strip_checksum(fields.next().unwrap_or_default());
            let lat_value = strip_checksum(fields.next().unwrap_or_default());
            let lat_dir = strip_checksum(fields.next().unwrap_or_default());
            let lon_value = strip_checksum(fields.next().unwrap_or_default());
            let lon_dir = strip_checksum(fields.next().unwrap_or_default());
            let fix_quality = strip_checksum(fields.next().unwrap_or_default());
            let satellites = strip_checksum(fields.next().unwrap_or_default());
            let hdop = strip_checksum(fields.next().unwrap_or_default());
            let altitude = strip_checksum(fields.next().unwrap_or_default());

            update_time(&mut state.utc_time, utc);
            update_coordinate(&mut state.latitude, "LAT", lat_value, lat_dir);
            update_coordinate(&mut state.longitude, "LON", lon_value, lon_dir);
            update_satellites(&mut state.satellites, satellites);
            update_altitude(&mut state.altitude, altitude);
            update_fix_status(&mut state.status, fix_quality);
            update_fix_quality(&mut state.fix_quality, fix_quality);
            update_hdop(&mut state.hdop, hdop);
        }
        "GSA" => {
            let _mode = strip_checksum(fields.next().unwrap_or_default());
            let fix_type = strip_checksum(fields.next().unwrap_or_default());
            for _ in 0..12 {
                let _ = fields.next();
            }
            let _pdop = strip_checksum(fields.next().unwrap_or_default());
            let hdop = strip_checksum(fields.next().unwrap_or_default());
            let _vdop = strip_checksum(fields.next().unwrap_or_default());

            update_fix_type(&mut state.fix_type, fix_type);
            update_hdop(&mut state.hdop, hdop);
        }
        "RMC" => {
            let utc = strip_checksum(fields.next().unwrap_or_default());
            let valid = strip_checksum(fields.next().unwrap_or_default());
            let lat_value = strip_checksum(fields.next().unwrap_or_default());
            let lat_dir = strip_checksum(fields.next().unwrap_or_default());
            let lon_value = strip_checksum(fields.next().unwrap_or_default());
            let lon_dir = strip_checksum(fields.next().unwrap_or_default());
            let speed_knots = strip_checksum(fields.next().unwrap_or_default());
            let course = strip_checksum(fields.next().unwrap_or_default());
            let date = strip_checksum(fields.next().unwrap_or_default());

            update_time(&mut state.utc_time, utc);
            update_coordinate(&mut state.latitude, "LAT", lat_value, lat_dir);
            update_coordinate(&mut state.longitude, "LON", lon_value, lon_dir);
            update_nav_status(&mut state.status, valid);
            update_speed_knots(&mut state.speed, speed_knots);
            update_course(&mut state.course, course);
            update_date(&mut state.date, date);
        }
        "VTG" => {
            let course = strip_checksum(fields.next().unwrap_or_default());
            let _course_true = strip_checksum(fields.next().unwrap_or_default());
            let _course_mag = strip_checksum(fields.next().unwrap_or_default());
            let _course_mag_unit = strip_checksum(fields.next().unwrap_or_default());
            let _speed_knots = strip_checksum(fields.next().unwrap_or_default());
            let _speed_knots_unit = strip_checksum(fields.next().unwrap_or_default());
            let speed_kmh = strip_checksum(fields.next().unwrap_or_default());

            update_course(&mut state.course, course);
            update_speed_kmh(&mut state.speed, speed_kmh);
        }
        _ => {}
    }
}

fn update_fix_status(target: &mut String<24>, fix_quality: &str) {
    target.clear();
    let value = strip_checksum(fix_quality);
    match value {
        "1" => target.push_str("FIX GPS").ok(),
        "2" => target.push_str("FIX DGPS").ok(),
        "4" => target.push_str("FIX RTK").ok(),
        "5" => target.push_str("FIX FLT").ok(),
        _ => target.push_str("SEARCH").ok(),
    };
}

fn update_fix_quality(target: &mut String<16>, fix_quality: &str) {
    target.clear();
    let value = strip_checksum(fix_quality);
    match value {
        "0" | "" => {
            target.push_str("none").ok();
        }
        "1" => {
            target.push_str("gps").ok();
        }
        "2" => {
            target.push_str("dgps").ok();
        }
        "4" => {
            target.push_str("rtk").ok();
        }
        "5" => {
            target.push_str("float").ok();
        }
        "6" => {
            target.push_str("dead").ok();
        }
        other => {
            push_truncated(target, other);
        }
    }
}

fn update_fix_type(target: &mut String<8>, fix_type: &str) {
    target.clear();
    match strip_checksum(fix_type) {
        "1" => {
            target.push_str("no-fix").ok();
        }
        "2" => {
            target.push_str("2D").ok();
        }
        "3" => {
            target.push_str("3D").ok();
        }
        "" => {
            target.push_str("--").ok();
        }
        other => {
            push_truncated(target, other);
        }
    }
}

fn update_hdop(target: &mut String<12>, hdop: &str) {
    target.clear();
    if hdop.is_empty() {
        target.push_str("--").ok();
        return;
    }
    push_truncated(target, hdop);
}

fn update_nav_status(target: &mut String<24>, valid: &str) {
    target.clear();
    if valid == "A" {
        target.push_str("FIX NAV").ok();
    } else {
        target.push_str("SEARCH").ok();
    }
}

fn update_satellites(target: &mut String<8>, satellites: &str) {
    target.clear();
    if satellites.is_empty() {
        target.push_str("--").ok();
    } else {
        target.push_str(satellites).ok();
    }
}

fn update_altitude(target: &mut String<20>, altitude: &str) {
    target.clear();
    if altitude.is_empty() {
        target.push_str("--").ok();
        return;
    }

    let _ = write!(target, "{} m", altitude);
}

fn update_speed_knots(target: &mut String<16>, speed: &str) {
    target.clear();
    if speed.is_empty() {
        target.push_str("--").ok();
        return;
    }

    let _ = write!(target, "{} kn", speed);
}

fn update_speed_kmh(target: &mut String<16>, speed: &str) {
    target.clear();
    if speed.is_empty() {
        target.push_str("--").ok();
        return;
    }

    let _ = write!(target, "{} kmh", speed);
}

fn update_course(target: &mut String<16>, course: &str) {
    target.clear();
    if course.is_empty() {
        target.push_str("--").ok();
        return;
    }

    let _ = write!(target, "{} deg", course);
}

fn update_date(target: &mut String<16>, date: &str) {
    target.clear();
    if date.len() < 6 {
        target.push_str("--/--/--").ok();
        return;
    }

    let _ = write!(target, "{}/{}/{}", &date[0..2], &date[2..4], &date[4..6]);
}

fn update_time(target: &mut String<16>, utc: &str) {
    target.clear();
    if utc.len() < 6 {
        target.push_str("--:--:--").ok();
        return;
    }

    let _ = write!(target, "{}:{}:{}", &utc[0..2], &utc[2..4], &utc[4..6]);
}

fn update_coordinate(target: &mut String<24>, label: &str, value: &str, direction: &str) {
    target.clear();
    if value.is_empty() || direction.is_empty() {
        target.push_str("--").ok();
        return;
    }

    let digits = match label {
        "LAT" => 2,
        _ => 3,
    };

    if value.len() <= digits {
        push_truncated(target, value);
        return;
    }

    let _ = write!(
        target,
        "{} {} {}",
        &value[..digits],
        &value[digits..],
        direction
    );
}

fn push_truncated<const N: usize>(target: &mut String<N>, value: &str) {
    target.clear();
    for ch in value.chars() {
        if target.len() == target.capacity() {
            break;
        }
        target.push(ch).ok();
    }
}

fn sentence_kind(sentence: &str) -> &str {
    let trimmed = sentence.strip_prefix('$').unwrap_or(sentence);
    if trimmed.len() >= 5 {
        &trimmed[2..5]
    } else {
        "---"
    }
}

fn strip_checksum(field: &str) -> &str {
    field.split('*').next().unwrap_or(field)
}
