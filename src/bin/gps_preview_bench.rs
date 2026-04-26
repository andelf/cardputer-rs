#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

use core::fmt::Write;

use cardputer_rs::{
    display::build_cardputer_display,
    init_logging,
    sdcard::{
        FixedTimeSource, MAX_OPEN_DIRS, MAX_OPEN_FILES, MAX_OPEN_VOLUMES, SdFatCard, SdSpiDevice,
        new_volume_manager, prepare_sdcard, sd_spi_config,
    },
    track as tracklib,
};
use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, Timer};
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_6X10, ascii::FONT_10X20},
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{Line, PrimitiveStyle, PrimitiveStyleBuilder, Rectangle},
    text::Text,
};
use embedded_sdmmc::{Directory, Mode as FileMode, VolumeIdx};
use esp_backtrace as _;
use esp_hal::{
    Blocking,
    clock::CpuClock,
    delay::Delay,
    gpio::{Level, Output, OutputConfig},
    interrupt::software::SoftwareInterruptControl,
    spi::{
        Mode,
        master::{Config as SpiConfig, Spi},
    },
    time::Rate,
    timer::timg::TimerGroup,
    usb_serial_jtag::UsbSerialJtag,
};
use heapless::String;
use log::info;

esp_bootloader_esp_idf::esp_app_desc!();

const TARGET_FILE: &str = "GPS0007.JSL";
const FILE_PREVIEW_BUF: usize = 256;
const FILE_PREVIEW_LINE: usize = 384;
const TRACK_MAX_POINTS: usize = 1024;
const TRACK_RAW_MAX_POINTS: usize = 4096;
const TRACK_TARGET_POINTS: usize = 300;
const TRACK_MERGE_DISTANCE_PX: i32 = 0;
const TRACK_RECT: Rectangle = Rectangle::new(Point::new(8, 38), Size::new(224, 90));

type BenchTrackState = tracklib::TrackState<TRACK_MAX_POINTS>;
type BenchRawTrackState = tracklib::RawTrackState<TRACK_RAW_MAX_POINTS>;

#[derive(Clone, Copy)]
struct BenchStats {
    mount_ms: u32,
    read_ms: u32,
    parse_ms: u32,
    simplify_ms: u32,
    render_ms: u32,
    bytes: u32,
    lines: u32,
    fixes: u32,
    kept: u32,
    dropped: u32,
}

struct BenchResult {
    stats: BenchStats,
    track: BenchTrackState,
}

#[allow(
    clippy::large_stack_frames,
    reason = "main is a common place to stage board bring-up state."
)]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    init_logging();

    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    let sw_int = SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    esp_rtos::start(timg0.timer0, sw_int.software_interrupt0);
    let _spawner = spawner;
    let _usb_serial = UsbSerialJtag::new(peripherals.USB_DEVICE);

    let _backlight = Output::new(peripherals.GPIO38, Level::High, OutputConfig::default());
    let rst = Output::new(peripherals.GPIO33, Level::High, OutputConfig::default());
    let dc = Output::new(peripherals.GPIO34, Level::Low, OutputConfig::default());
    let lcd_cs = Output::new(peripherals.GPIO37, Level::Low, OutputConfig::default());
    let lcd_spi: Spi<'_, Blocking> = Spi::new(
        peripherals.SPI3,
        SpiConfig::default()
            .with_frequency(Rate::from_mhz(40))
            .with_mode(Mode::_0),
    )
    .expect("failed to create SPI3 for display")
    .with_sck(peripherals.GPIO36)
    .with_mosi(peripherals.GPIO35);
    let mut delay = Delay::new();
    let mut display_buf = [0u8; 512];
    let mut display =
        build_cardputer_display(lcd_spi, dc, lcd_cs, rst, &mut display_buf, &mut delay)
            .expect("failed to init Cardputer display");

    draw_boot(&mut display).ok();

    let spi: Spi<'_, Blocking> = Spi::new(peripherals.SPI2, sd_spi_config())
        .expect("failed to create SPI2 for SD")
        .with_sck(peripherals.GPIO40)
        .with_mosi(peripherals.GPIO14)
        .with_miso(peripherals.GPIO39);
    let _lora_nss = Output::new(peripherals.GPIO5, Level::High, OutputConfig::default());
    let sd_cs = Output::new(peripherals.GPIO12, Level::High, OutputConfig::default());
    let spi_device = SdSpiDevice::new(spi, sd_cs, Delay::new())
        .expect("failed to build exclusive SPI device for SD");
    let sdcard: SdFatCard<'_> = embedded_sdmmc::SdCard::new(spi_device, Delay::new());
    prepare_sdcard(&sdcard).expect("failed to initialize SD card before benchmark");
    let volume_mgr = new_volume_manager(sdcard);

    let bench1 = run_bench(&volume_mgr).unwrap_or_else(|err| {
        info!("gps_preview_bench error: {}", err.as_str());
        esp_println::println!("gps_preview_bench error: {}", err.as_str());
        draw_error(&mut display, err.as_str()).ok();
        loop {
            let _ = &display;
            esp_println::println!("gps_preview_bench error: {}", err.as_str());
            std_sleep();
        }
    });
    let bench2 = run_bench(&volume_mgr).unwrap_or(bench1);
    draw_results(&mut display, &bench2).ok();

    loop {
        info!(
            "gps_preview_bench target={} mount={}ms read={}ms parse={}ms simplify={}ms render={}ms bytes={} lines={} fixes={} kept={} dropped={}",
            TARGET_FILE,
            bench2.stats.mount_ms,
            bench2.stats.read_ms,
            bench2.stats.parse_ms,
            bench2.stats.simplify_ms,
            bench2.stats.render_ms,
            bench2.stats.bytes,
            bench2.stats.lines,
            bench2.stats.fixes,
            bench2.stats.kept,
            bench2.stats.dropped,
        );
        esp_println::println!(
            "gps_preview_bench target={} mount={}ms read={}ms parse={}ms simplify={}ms render={}ms bytes={} lines={} fixes={} kept={} dropped={}",
            TARGET_FILE,
            bench2.stats.mount_ms,
            bench2.stats.read_ms,
            bench2.stats.parse_ms,
            bench2.stats.simplify_ms,
            bench2.stats.render_ms,
            bench2.stats.bytes,
            bench2.stats.lines,
            bench2.stats.fixes,
            bench2.stats.kept,
            bench2.stats.dropped,
        );
        Timer::after(Duration::from_secs(1)).await;
    }
}

fn run_bench(
    volume_mgr: &cardputer_rs::sdcard::SdVolumeManager<'_>,
) -> Result<BenchResult, String<64>> {
    let mount_start = Instant::now();
    let volume = volume_mgr.open_volume(VolumeIdx(0)).map_err(format_err)?;
    let root_dir = volume.open_root_dir().map_err(format_err)?;
    let mount_ms = millis_since(mount_start);

    let read_start = Instant::now();
    let bytes = read_only_bytes(&root_dir)?;
    let read_ms = millis_since(read_start);

    let parse_start = Instant::now();
    let (lines, fixes) = parse_only(&root_dir)?;
    let parse_ms = millis_since(parse_start);

    let simplify_start = Instant::now();
    let (track, dropped) = build_preview_track(&root_dir)?;
    let simplify_ms = millis_since(simplify_start);

    let kept = track.len as u32;
    let render_start = Instant::now();
    let _ = measure_render(&track);
    let render_ms = millis_since(render_start);

    Ok(BenchResult {
        stats: BenchStats {
            mount_ms,
            read_ms,
            parse_ms,
            simplify_ms,
            render_ms,
            bytes,
            lines,
            fixes,
            kept,
            dropped,
        },
        track,
    })
}

fn read_only_bytes(
    root_dir: &Directory<
        '_,
        SdFatCard<'_>,
        FixedTimeSource,
        MAX_OPEN_DIRS,
        MAX_OPEN_FILES,
        MAX_OPEN_VOLUMES,
    >,
) -> Result<u32, String<64>> {
    let file = root_dir
        .open_file_in_dir(TARGET_FILE, FileMode::ReadOnly)
        .map_err(format_err)?;
    let mut chunk = [0u8; FILE_PREVIEW_BUF];
    let mut bytes = 0u32;
    loop {
        let read_len = file.read(&mut chunk).map_err(format_err)?;
        if read_len == 0 {
            break;
        }
        bytes = bytes.wrapping_add(read_len as u32);
    }
    Ok(bytes)
}

fn parse_only(
    root_dir: &Directory<
        '_,
        SdFatCard<'_>,
        FixedTimeSource,
        MAX_OPEN_DIRS,
        MAX_OPEN_FILES,
        MAX_OPEN_VOLUMES,
    >,
) -> Result<(u32, u32), String<64>> {
    let file = root_dir
        .open_file_in_dir(TARGET_FILE, FileMode::ReadOnly)
        .map_err(format_err)?;
    let mut chunk = [0u8; FILE_PREVIEW_BUF];
    let mut line = String::<FILE_PREVIEW_LINE>::new();
    let mut lines = 0u32;
    let mut fixes = 0u32;

    loop {
        let read_len = file.read(&mut chunk).map_err(format_err)?;
        if read_len == 0 {
            break;
        }
        for &byte in &chunk[..read_len] {
            if byte == b'\n' {
                if !line.is_empty() {
                    lines = lines.wrapping_add(1);
                    if let Some(status) = extract_json_field(line.as_str(), "status")
                        && status.starts_with("FIX")
                    {
                        fixes = fixes.wrapping_add(1);
                    }
                    if let (Some(lat), Some(lon)) = (
                        extract_json_field(line.as_str(), "lat"),
                        extract_json_field(line.as_str(), "lon"),
                    ) {
                        let speed = extract_json_field(line.as_str(), "speed").unwrap_or("--");
                        let _ = tracklib::parse_track_point(lat, lon, speed);
                    }
                }
                line.clear();
            } else if byte != b'\r' && line.len() + 1 < FILE_PREVIEW_LINE {
                line.push(byte as char).ok();
            }
        }
    }

    if !line.is_empty() {
        lines = lines.wrapping_add(1);
    }

    Ok((lines, fixes))
}

fn build_preview_track(
    root_dir: &Directory<
        '_,
        SdFatCard<'_>,
        FixedTimeSource,
        MAX_OPEN_DIRS,
        MAX_OPEN_FILES,
        MAX_OPEN_VOLUMES,
    >,
) -> Result<(BenchTrackState, u32), String<64>> {
    let file = root_dir
        .open_file_in_dir(TARGET_FILE, FileMode::ReadOnly)
        .map_err(format_err)?;
    let mut raw = BenchRawTrackState::new();
    let mut track = BenchTrackState::new();
    let mut chunk = [0u8; FILE_PREVIEW_BUF];
    let mut line = String::<FILE_PREVIEW_LINE>::new();

    loop {
        let read_len = file.read(&mut chunk).map_err(format_err)?;
        if read_len == 0 {
            break;
        }
        for &byte in &chunk[..read_len] {
            if byte == b'\n' {
                if let (Some(lat), Some(lon)) = (
                    extract_json_field(line.as_str(), "lat"),
                    extract_json_field(line.as_str(), "lon"),
                ) {
                    let speed = extract_json_field(line.as_str(), "speed").unwrap_or("--");
                    if let Some(point) = tracklib::parse_track_point(lat, lon, speed) {
                        raw.push(point);
                    }
                }
                line.clear();
            } else if byte != b'\r' && line.len() + 1 < FILE_PREVIEW_LINE {
                line.push(byte as char).ok();
            }
        }
    }

    track.rebuild_from_raw(&raw, TRACK_TARGET_POINTS, TRACK_MERGE_DISTANCE_PX);
    let dropped = track.compressed_count;
    Ok((track, dropped))
}

fn draw_boot<D>(display: &mut D) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let bg = Rgb565::new(1, 6, 10);
    let panel = Rgb565::new(3, 14, 20);
    let stroke = Rgb565::new(7, 30, 36);
    let title = MonoTextStyle::new(&FONT_10X20, Rgb565::WHITE);
    let body = MonoTextStyle::new(&FONT_6X10, Rgb565::new(25, 55, 31));
    display.clear(bg)?;
    Rectangle::new(Point::new(3, 3), Size::new(234, 128))
        .into_styled(
            PrimitiveStyleBuilder::new()
                .fill_color(panel)
                .stroke_color(stroke)
                .stroke_width(1)
                .build(),
        )
        .draw(display)?;
    Text::new("PREVIEW BENCH", Point::new(12, 28), title).draw(display)?;
    Text::new(TARGET_FILE, Point::new(12, 48), body).draw(display)?;
    Text::new("run1+run2 warm bench", Point::new(12, 62), body).draw(display)?;
    Ok(())
}

fn draw_results<D>(display: &mut D, bench: &BenchResult) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let stats = &bench.stats;
    let bg = Rgb565::new(1, 6, 10);
    let panel = Rgb565::new(3, 14, 20);
    let stroke = Rgb565::new(7, 30, 36);
    let title = MonoTextStyle::new(&FONT_10X20, Rgb565::WHITE);
    let body = MonoTextStyle::new(&FONT_6X10, Rgb565::new(25, 55, 31));
    let dim = MonoTextStyle::new(&FONT_6X10, Rgb565::new(13, 28, 24));
    display.clear(bg)?;
    Rectangle::new(Point::new(3, 3), Size::new(234, 128))
        .into_styled(
            PrimitiveStyleBuilder::new()
                .fill_color(panel)
                .stroke_color(stroke)
                .stroke_width(1)
                .build(),
        )
        .draw(display)?;
    Text::new("PREVIEW BENCH", Point::new(12, 28), title).draw(display)?;

    let mut line = String::<48>::new();
    let _ = write!(line, "mount   {:>5} ms", stats.mount_ms);
    Text::new(line.as_str(), Point::new(12, 48), body).draw(display)?;
    line.clear();
    let _ = write!(line, "read    {:>5} ms", stats.read_ms);
    Text::new(line.as_str(), Point::new(12, 60), body).draw(display)?;
    line.clear();
    let _ = write!(line, "parse   {:>5} ms", stats.parse_ms);
    Text::new(line.as_str(), Point::new(12, 72), body).draw(display)?;
    line.clear();
    let _ = write!(line, "simpl   {:>5} ms", stats.simplify_ms);
    Text::new(line.as_str(), Point::new(12, 84), body).draw(display)?;
    line.clear();
    let _ = write!(line, "render  {:>5} ms", stats.render_ms);
    Text::new(line.as_str(), Point::new(12, 96), body).draw(display)?;
    line.clear();
    let _ = write!(line, "bytes {}  lines {}", stats.bytes / 1024, stats.lines);
    Text::new(line.as_str(), Point::new(12, 108), dim).draw(display)?;
    line.clear();
    let _ = write!(
        line,
        "fix {} kept {} drop {}",
        stats.fixes, stats.kept, stats.dropped
    );
    Text::new(line.as_str(), Point::new(12, 120), dim).draw(display)?;

    draw_track_preview(display, &bench.track)?;
    Ok(())
}

fn draw_track_preview<D>(display: &mut D, track: &BenchTrackState) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    TRACK_RECT
        .into_styled(
            PrimitiveStyleBuilder::new()
                .stroke_color(Rgb565::new(7, 30, 36))
                .stroke_width(1)
                .build(),
        )
        .draw(display)?;
    let mid_x = TRACK_RECT.top_left.x + (TRACK_RECT.size.width as i32 / 2);
    let mid_y = TRACK_RECT.top_left.y + (TRACK_RECT.size.height as i32 / 2);
    Line::new(
        Point::new(TRACK_RECT.top_left.x + 1, mid_y),
        Point::new(
            TRACK_RECT.top_left.x + TRACK_RECT.size.width as i32 - 2,
            mid_y,
        ),
    )
    .into_styled(PrimitiveStyle::with_stroke(Rgb565::new(6, 24, 30), 1))
    .draw(display)?;
    Line::new(
        Point::new(mid_x, TRACK_RECT.top_left.y + 1),
        Point::new(
            mid_x,
            TRACK_RECT.top_left.y + TRACK_RECT.size.height as i32 - 2,
        ),
    )
    .into_styled(PrimitiveStyle::with_stroke(Rgb565::new(6, 24, 30), 1))
    .draw(display)?;
    if track.len == 0 {
        return Ok(());
    }
    let bounds = track.padded_bounds().unwrap_or((0, 1, 0, 1));
    let mut previous = tracklib::map_track_point_into_rect(track.points[0], bounds, TRACK_RECT);
    for point in track.points[1..track.len].iter().copied() {
        let next = tracklib::map_track_point_into_rect(point, bounds, TRACK_RECT);
        Line::new(previous, next)
            .into_styled(PrimitiveStyle::with_stroke(Rgb565::WHITE, 1))
            .draw(display)?;
        previous = next;
    }
    Ok(())
}

fn measure_render(track: &BenchTrackState) -> u32 {
    if track.len == 0 {
        return 0;
    }
    let bounds = track.padded_bounds().unwrap_or((0, 1, 0, 1));
    let mut segments = 0u32;
    let mut previous = tracklib::map_track_point_into_rect(track.points[0], bounds, TRACK_RECT);
    for point in track.points[1..track.len].iter().copied() {
        let next = tracklib::map_track_point_into_rect(point, bounds, TRACK_RECT);
        if previous != next {
            segments = segments.wrapping_add(1);
        }
        previous = next;
    }
    segments
}

fn extract_json_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let mut pattern = String::<24>::new();
    let _ = write!(pattern, "\"{}\":\"", key);
    let start = line.find(pattern.as_str())?;
    let tail = &line[start + pattern.len()..];
    let end = tail.find('"')?;
    Some(&tail[..end])
}

fn millis_since(start: Instant) -> u32 {
    start.elapsed().as_millis() as u32
}

fn format_err<E: core::fmt::Debug>(err: E) -> String<64> {
    let mut out = String::<64>::new();
    let _ = write!(out, "{:?}", err);
    out
}

fn draw_error<D>(display: &mut D, message: &str) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    display.clear(Rgb565::new(1, 6, 10))?;
    let title = MonoTextStyle::new(&FONT_10X20, Rgb565::WHITE);
    let body = MonoTextStyle::new(&FONT_6X10, Rgb565::new(25, 55, 31));
    Text::new("BENCH ERR", Point::new(12, 28), title).draw(display)?;
    Text::new(message, Point::new(12, 52), body).draw(display)?;
    Ok(())
}

fn std_sleep() {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(1) {}
}
