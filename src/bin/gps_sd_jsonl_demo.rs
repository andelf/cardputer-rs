#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

#[path = "../gps.rs"]
mod gps;

use core::fmt::Write;

use cardputer_rs::{
    board::pins,
    display::build_cardputer_display,
    init_logging,
    keyboard::{Key, SpecialKey, Tca8418Keyboard},
    sdcard::{
        SdFatCard, SdFile, SdSpiDevice, SdVolumeManager, new_volume_manager, open_raw_root_dir0,
        prepare_sdcard, sd_spi_config,
    },
    track as tracklib,
};
use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, Timer};
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_6X10, ascii::FONT_8X13, ascii::FONT_10X20},
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{Circle, Line, PrimitiveStyle, PrimitiveStyleBuilder, Rectangle},
    text::Text,
};
use embedded_sdmmc::{Mode as FileMode, RawDirectory};
use esp_backtrace as _;
use esp_hal::{
    Blocking,
    clock::CpuClock,
    delay::Delay,
    dma::DmaRxBuf,
    dma_buffers,
    gpio::{Level, Output, OutputConfig},
    i2c::master::{Config as I2cConfig, I2c},
    interrupt::software::SoftwareInterruptControl,
    spi::{
        Mode,
        master::{Config as SpiConfig, Spi},
    },
    time::Rate,
    timer::timg::TimerGroup,
    uart::uhci::Uhci,
    uart::{self, Config as UartConfig, DataBits, Parity, RxConfig, StopBits, Uart},
    usb_serial_jtag::UsbSerialJtag,
};
use heapless::{String, Vec};
use log::{info, warn};
esp_bootloader_esp_idf::esp_app_desc!();

const GPS_BAUD: u32 = 115_200;
const GPS_SEQ_FILE: &str = "GPSSEQ.TXT";
const LOG_INTERVAL_MS: u64 = 1_000;
const FLUSH_EVERY_LINES: u32 = 10;
const TRACK_REDRAW_INTERVAL_MS: u64 = 300;
const TEXT_LINE_W: u32 = 216;
const TEXT_LINE_H: u32 = 13;
const STATUS_MAX_CHARS: usize = 35;
const TRACK_MAX_POINTS: usize = 1024;
const TRACK_RAW_MAX_POINTS: usize = 4096;
const TRACK_TARGET_POINTS: usize = 100;
const TRACK_SCREEN_MERGE_DISTANCE_PX: i32 = 1;
const TRACK_RECT: Rectangle = Rectangle::new(Point::new(72, 6), Size::new(160, 122));
const TRACK_FB_W: usize = 160;
const TRACK_FB_H: usize = 122;
const FILE_LIST_MAX: usize = 24;
const FILE_LIST_VISIBLE: usize = 6;
const FILE_PREVIEW_BUF: usize = 256;
const FILE_PREVIEW_LINE: usize = 384;
const FILE_LIST_RECT: Rectangle = Rectangle::new(Point::new(7, 36), Size::new(82, 70));
const FILE_PREVIEW_RECT: Rectangle = Rectangle::new(Point::new(93, 9), Size::new(138, 106));

type DemoTrackState = tracklib::TrackState<TRACK_MAX_POINTS>;
type DemoRawTrackState = tracklib::RawTrackState<TRACK_RAW_MAX_POINTS>;
type DemoTrackRenderCache = tracklib::TrackRenderCache;

#[derive(Clone, Copy, Eq, PartialEq)]
enum ViewMode {
    Status,
    Track,
    Files,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum LoggerPhase {
    Idle,
    Recording,
    Paused,
}

#[derive(Clone, Copy)]
enum NavDirection {
    Previous,
    Next,
}

#[derive(Clone)]
struct LogFileEntry {
    name: String<12>,
    size: u32,
}

struct FilePreviewState {
    file_name: String<12>,
    status: String<32>,
    info_a: String<48>,
    info_b: String<48>,
    info_c: String<48>,
    summary: String<80>,
    distance_dm: u32,
    loaded: bool,
    track: DemoTrackState,
}

impl FilePreviewState {
    fn new() -> Self {
        let mut state = Self {
            file_name: String::new(),
            status: String::new(),
            info_a: String::new(),
            info_b: String::new(),
            info_c: String::new(),
            summary: String::new(),
            distance_dm: 0,
            loaded: false,
            track: DemoTrackState::new(),
        };
        state.status.push_str("No preview").ok();
        state.info_a.push_str("Select a file").ok();
        state
    }

    fn set_status(&mut self, value: &str) {
        self.status.clear();
        self.status.push_str(value).ok();
    }

    fn set_summary(&mut self, value: &str) {
        self.summary.clear();
        self.summary.push_str(value).ok();
    }
}

struct FileBrowserState {
    files: Vec<LogFileEntry, FILE_LIST_MAX>,
    selected: usize,
    scroll: usize,
    dirty: bool,
    preview: FilePreviewState,
    confirm_delete: bool,
}

impl FileBrowserState {
    fn new() -> Self {
        Self {
            files: Vec::new(),
            selected: 0,
            scroll: 0,
            dirty: true,
            preview: FilePreviewState::new(),
            confirm_delete: false,
        }
    }

    fn selected_file(&self) -> Option<&LogFileEntry> {
        self.files.get(self.selected)
    }

    fn sync_scroll(&mut self) {
        if self.selected < self.scroll {
            self.scroll = self.selected;
        }
        if self.selected >= self.scroll + FILE_LIST_VISIBLE {
            self.scroll = self.selected + 1 - FILE_LIST_VISIBLE;
        }
    }

    fn move_selection(&mut self, delta: i32) -> bool {
        if self.files.is_empty() {
            return false;
        }
        let old = self.selected;
        if delta < 0 {
            self.selected = self.selected.saturating_sub((-delta) as usize);
        } else {
            self.selected = (self.selected + delta as usize).min(self.files.len() - 1);
        }
        self.sync_scroll();
        let changed = self.selected != old;
        self.dirty |= changed;
        changed
    }
}

struct TrackFrameBuffer<'a> {
    pixels: &'a mut [Rgb565],
}

impl OriginDimensions for TrackFrameBuffer<'_> {
    fn size(&self) -> Size {
        Size::new(TRACK_FB_W as u32, TRACK_FB_H as u32)
    }
}

impl DrawTarget for TrackFrameBuffer<'_> {
    type Color = Rgb565;
    type Error = core::convert::Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(point, color) in pixels {
            if point.x < 0 || point.y < 0 {
                continue;
            }
            let x = point.x as usize;
            let y = point.y as usize;
            if x >= TRACK_FB_W || y >= TRACK_FB_H {
                continue;
            }
            self.pixels[y * TRACK_FB_W + x] = color;
        }
        Ok(())
    }
}

static mut TRACK_FB: [Rgb565; TRACK_FB_W * TRACK_FB_H] = [Rgb565::BLACK; TRACK_FB_W * TRACK_FB_H];
static mut TRACK_FB_PREV: [Rgb565; TRACK_FB_W * TRACK_FB_H] =
    [Rgb565::BLACK; TRACK_FB_W * TRACK_FB_H];

struct LoggerStatus {
    sd: String<32>,
    last_error: String<64>,
    gps_rx: u32,
    hdop: String<12>,
    fix_quality: String<16>,
    fix_type: String<8>,
    written: u32,
    flushed: u32,
    pending_flush: u32,
    distance_dm: u32,
    sequence: u32,
    recording: bool,
    paused: bool,
    file_name: String<12>,
}

impl LoggerStatus {
    fn new() -> Self {
        let mut status = Self {
            sd: String::new(),
            last_error: String::new(),
            gps_rx: 0,
            hdop: String::new(),
            fix_quality: String::new(),
            fix_type: String::new(),
            written: 0,
            flushed: 0,
            pending_flush: 0,
            distance_dm: 0,
            sequence: 0,
            recording: false,
            paused: false,
            file_name: String::new(),
        };
        status.sd.push_str("BOOT").ok();
        status.last_error.push_str("--").ok();
        status.file_name.push_str("--").ok();
        status
    }

    fn set_sd(&mut self, value: &str) {
        self.sd.clear();
        self.sd.push_str(value).ok();
    }

    fn set_error<E: core::fmt::Debug>(&mut self, err: E) {
        self.last_error.clear();
        let _ = write!(self.last_error, "{:?}", err);
    }

    fn phase(&self) -> LoggerPhase {
        match (self.recording, self.paused) {
            (false, _) => LoggerPhase::Idle,
            (true, true) => LoggerPhase::Paused,
            (true, false) => LoggerPhase::Recording,
        }
    }
}

struct StatusUiCache {
    sd: String<48>,
    gps: String<48>,
    jsonl: String<48>,
    flush: String<48>,
    quality: String<48>,
    error: String<48>,
}

impl StatusUiCache {
    fn new() -> Self {
        Self {
            sd: String::new(),
            gps: String::new(),
            jsonl: String::new(),
            flush: String::new(),
            quality: String::new(),
            error: String::new(),
        }
    }

    fn clear(&mut self) {
        self.sd.clear();
        self.gps.clear();
        self.jsonl.clear();
        self.flush.clear();
        self.quality.clear();
        self.error.clear();
    }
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
    let mut logger_status = LoggerStatus::new();
    let mut ui_cache = StatusUiCache::new();
    let mut view = ViewMode::Status;
    draw_static_ui(&mut display, view).ok();
    draw_status(&mut display, &logger_status, &mut ui_cache).ok();

    let uart_config = UartConfig::default()
        .with_baudrate(GPS_BAUD)
        .with_rx(
            RxConfig::default()
                .with_fifo_full_threshold(1)
                .with_timeout(1),
        )
        .with_data_bits(DataBits::_8)
        .with_parity(Parity::None)
        .with_stop_bits(StopBits::_1);
    let gps_uart = Uart::new(peripherals.UART1, uart_config)
        .expect("failed to create UART1 for GPS")
        .with_tx(peripherals.GPIO13)
        .with_rx(peripherals.GPIO15);
    let (rx_buffer, rx_descriptors, _, _) = dma_buffers!(4092);
    let dma_rx = DmaRxBuf::new(rx_descriptors, rx_buffer).expect("failed to allocate GPS DMA rx");
    let mut uhci = Uhci::new(gps_uart, peripherals.UHCI0, peripherals.DMA_CH0).into_async();
    uhci.apply_rx_config(&uart::uhci::RxConfig::default().with_chunk_limit(512))
        .expect("failed to apply UHCI rx config");
    uhci.apply_tx_config(&uart::uhci::TxConfig::default())
        .expect("failed to apply UHCI tx config");
    let gps = gps::spawn_uhci_service(&spawner, uhci, dma_rx);

    let i2c = I2c::new(
        peripherals.I2C0,
        I2cConfig::default().with_frequency(Rate::from_khz(100)),
    )
    .expect("failed to create I2C0")
    .with_sda(peripherals.GPIO8)
    .with_scl(peripherals.GPIO9);
    let mut keyboard = Tca8418Keyboard::new(i2c);
    keyboard.init().expect("failed to init keyboard");

    logger_status.set_sd("Checking SD");
    draw_status(&mut display, &logger_status, &mut ui_cache).ok();

    let spi: Spi<'_, Blocking> = Spi::new(peripherals.SPI2, sd_spi_config())
        .expect("failed to create SPI2 for SD")
        .with_sck(peripherals.GPIO40)
        .with_mosi(peripherals.GPIO14)
        .with_miso(peripherals.GPIO39);
    // LoRa caps share the SD SPI bus on GPIO40/14/39. Keep SX1262 NSS high so
    // the expansion board stays deselected while this example owns the bus for SD.
    let _lora_nss = Output::new(peripherals.GPIO5, Level::High, OutputConfig::default());
    let sd_cs = Output::new(peripherals.GPIO12, Level::High, OutputConfig::default());
    let spi_device = SdSpiDevice::new(spi, sd_cs, Delay::new())
        .expect("failed to build exclusive SPI device for SD");
    let sdcard: SdFatCard<'_> = embedded_sdmmc::SdCard::new(spi_device, Delay::new());
    let card_size = loop {
        match prepare_sdcard(&sdcard) {
            Ok(bytes) => break bytes,
            Err(err) => {
                warn!("waiting for SD card: {:?}", err);
                let snapshot = gps.snapshot();
                logger_status.gps_rx = snapshot.sentence_count;
                logger_status.sequence = snapshot.sequence;
                logger_status.set_sd("SD no response");
                logger_status.set_error(err);
                draw_status(&mut display, &logger_status, &mut ui_cache).ok();
                Timer::after(Duration::from_secs(1)).await;
            }
        }
    };
    logger_status.set_sd("SD ready");
    logger_status.last_error.clear();
    logger_status.last_error.push_str("--").ok();
    draw_status(&mut display, &logger_status, &mut ui_cache).ok();
    let volume_mgr: SdVolumeManager<'_> = new_volume_manager(sdcard);

    info!(
        "gps sd jsonl logger ready, sd_bytes={}, gps_tx={}, gps_rx={}, sd_cs={}",
        card_size,
        pins::GPS_TX,
        pins::GPS_RX,
        pins::SD_CS
    );

    run_logger(
        &volume_mgr,
        gps,
        &mut keyboard,
        &mut display,
        &mut ui_cache,
        &mut view,
        logger_status,
    )
    .await;
}

async fn run_logger<'a, D>(
    volume_mgr: &'a SdVolumeManager<'a>,
    gps: gps::GpsHandle,
    keyboard: &mut Tca8418Keyboard<I2c<'static, Blocking>>,
    display: &mut D,
    ui_cache: &mut StatusUiCache,
    view: &mut ViewMode,
    mut logger_status: LoggerStatus,
) -> !
where
    D: DrawTarget<Color = Rgb565>,
{
    logger_status.set_sd("Root");
    draw_status(display, &logger_status, ui_cache).ok();
    // SAFETY: this task owns one raw root directory for its full lifetime.
    let root_dir = unsafe { open_raw_root_dir0(volume_mgr) };
    logger_status.set_sd("Open file");
    draw_status(display, &logger_status, ui_cache).ok();
    logger_status.set_sd("Ready");
    logger_status.last_error.clear();
    logger_status.last_error.push_str("--").ok();
    draw_status(display, &logger_status, ui_cache).ok();

    let mut last_sequence = 0u32;
    let mut last_log = Instant::now();
    let mut pending_flush = 0u32;
    let mut active_log_file: Option<SdFile<'_>> = None;
    let mut next_file_sequence = read_gps_sequence(volume_mgr, root_dir);
    let mut track = DemoTrackState::new();
    let mut raw_track = DemoRawTrackState::new();
    let mut track_render = DemoTrackRenderCache::new();
    let mut last_track_draw = Instant::now() - Duration::from_millis(TRACK_REDRAW_INTERVAL_MS);
    let mut browser = FileBrowserState::new();
    refresh_file_browser(volume_mgr, root_dir, &mut browser);

    loop {
        while let Some(event) = keyboard.poll_event().expect("keyboard poll failed") {
            if !event.pressed {
                continue;
            }
            match event.key {
                Key::Special(SpecialKey::Enter) => {
                    if *view == ViewMode::Files
                        && browser.confirm_delete
                        && !logger_status.recording
                    {
                        if let Some(entry) = browser.selected_file().cloned() {
                            match volume_mgr.delete_file_in_dir(root_dir, entry.name.as_str()) {
                                Ok(()) => {
                                    logger_status.set_sd("Deleted");
                                    logger_status.last_error.clear();
                                    logger_status.last_error.push_str("--").ok();
                                    refresh_file_browser(volume_mgr, root_dir, &mut browser);
                                }
                                Err(err) => {
                                    logger_status.set_sd("Delete err");
                                    logger_status.set_error(&err);
                                }
                            }
                        }
                        browser.confirm_delete = false;
                        browser.dirty = true;
                    } else if *view == ViewMode::Files && !logger_status.recording {
                        browser.dirty = true;
                    } else if *view == ViewMode::Status && !logger_status.recording {
                        let file_name = build_gps_log_file_name(next_file_sequence);
                        match volume_mgr
                            .open_file_in_dir(
                                root_dir,
                                file_name.as_str(),
                                FileMode::ReadWriteCreateOrTruncate,
                            )
                            .map(|file| file.to_file(volume_mgr))
                        {
                            Ok(file) => {
                                active_log_file = Some(file);
                                write_gps_sequence(volume_mgr, root_dir, next_file_sequence + 1);
                                next_file_sequence = next_file_sequence.wrapping_add(1).max(1);
                                pending_flush = 0;
                                last_sequence = 0;
                                last_log = Instant::now() - Duration::from_millis(LOG_INTERVAL_MS);
                                logger_status.recording = true;
                                logger_status.paused = false;
                                logger_status.written = 0;
                                logger_status.flushed = 0;
                                logger_status.pending_flush = 0;
                                logger_status.distance_dm = 0;
                                logger_status.file_name.clear();
                                logger_status.file_name.push_str(file_name.as_str()).ok();
                                logger_status.set_sd("Recording");
                                logger_status.last_error.clear();
                                logger_status.last_error.push_str("--").ok();
                                track.clear();
                                raw_track.clear();
                                track_render.invalidate();
                                *view = ViewMode::Status;
                                browser.dirty = true;
                                info!("gps logging started: {}", file_name);
                            }
                            Err(err) => {
                                logger_status.set_sd("Open err");
                                logger_status.set_error(&err);
                                warn!("failed to open gps log: {:?}", err);
                            }
                        }
                    }
                }
                Key::Special(SpecialKey::Esc) => {
                    if *view == ViewMode::Files && browser.confirm_delete {
                        browser.confirm_delete = false;
                        browser.dirty = true;
                    } else if *view == ViewMode::Status && logger_status.recording {
                        let mut stop_ready = true;
                        if let Some(file) = active_log_file.as_ref() {
                            if let Err(err) = file.flush() {
                                warn!("failed to flush gps jsonl on stop: {:?}", err);
                                logger_status.set_sd("Flush err");
                                logger_status.set_error(err);
                                stop_ready = false;
                            } else if pending_flush > 0 {
                                logger_status.flushed = logger_status.flushed.wrapping_add(1);
                            }
                        }
                        if let Some(file) = active_log_file.take() {
                            if let Err(err) = file.close() {
                                warn!("failed to close gps jsonl on stop: {:?}", err);
                                logger_status.set_sd("Close err");
                                logger_status.set_error(err);
                                stop_ready = false;
                            }
                        }
                        pending_flush = 0;
                        logger_status.pending_flush = 0;
                        logger_status.recording = false;
                        logger_status.paused = false;
                        if stop_ready {
                            logger_status.set_sd("Stopped");
                            logger_status.last_error.clear();
                            logger_status.last_error.push_str("--").ok();
                        }
                        refresh_file_browser(volume_mgr, root_dir, &mut browser);
                        select_file_by_name(&mut browser, logger_status.file_name.as_str());
                        prepare_file_preview_loading(&mut browser);
                        draw_file_browser(display, &browser).ok();
                        refresh_file_preview(volume_mgr, root_dir, &mut browser, &mut raw_track);
                        info!("gps logging stopped");
                    } else if *view == ViewMode::Files {
                        *view = ViewMode::Status;
                        ui_cache.clear();
                        draw_static_ui(display, *view).ok();
                    }
                }
                Key::Char('p') | Key::Char('P') => {
                    if logger_status.recording {
                        if logger_status.paused {
                            logger_status.paused = false;
                            logger_status.set_sd("Recording");
                            logger_status.last_error.clear();
                            logger_status.last_error.push_str("--").ok();
                            info!("gps logging resumed");
                        } else {
                            let mut pause_ready = true;
                            if let Some(file) = active_log_file.as_ref() {
                                if pending_flush > 0 {
                                    if let Err(err) = file.flush() {
                                        warn!("failed to flush gps jsonl on pause: {:?}", err);
                                        logger_status.set_sd("Flush err");
                                        logger_status.set_error(err);
                                        pause_ready = false;
                                    } else {
                                        logger_status.flushed =
                                            logger_status.flushed.wrapping_add(1);
                                        pending_flush = 0;
                                        logger_status.pending_flush = 0;
                                    }
                                }
                            }
                            logger_status.paused = true;
                            if pause_ready {
                                logger_status.set_sd("Paused");
                                logger_status.last_error.clear();
                                logger_status.last_error.push_str("--").ok();
                            }
                            info!("gps logging paused");
                        }
                    }
                }
                Key::Special(SpecialKey::Backspace) => {
                    if *view == ViewMode::Files
                        && !logger_status.recording
                        && !browser.files.is_empty()
                    {
                        browser.confirm_delete = !browser.confirm_delete;
                        browser.dirty = true;
                    }
                }
                Key::Special(SpecialKey::Up) | Key::Char(';') => {
                    if *view == ViewMode::Files {
                        if !browser.confirm_delete && browser.move_selection(-1) {
                            prepare_file_preview_loading(&mut browser);
                            draw_file_browser(display, &browser).ok();
                            refresh_file_preview(
                                volume_mgr,
                                root_dir,
                                &mut browser,
                                &mut raw_track,
                            );
                        }
                    } else {
                        enter_next_view(
                            next_view(*view, NavDirection::Previous, logger_status.phase()),
                            view,
                            display,
                            ui_cache,
                            volume_mgr,
                            root_dir,
                            &mut browser,
                            &mut raw_track,
                            &mut track,
                            &mut track_render,
                            &logger_status,
                        );
                    }
                }
                Key::Special(SpecialKey::Down) | Key::Char('.') => {
                    if *view == ViewMode::Files {
                        if !browser.confirm_delete && browser.move_selection(1) {
                            prepare_file_preview_loading(&mut browser);
                            draw_file_browser(display, &browser).ok();
                            refresh_file_preview(
                                volume_mgr,
                                root_dir,
                                &mut browser,
                                &mut raw_track,
                            );
                        }
                    } else {
                        enter_next_view(
                            next_view(*view, NavDirection::Next, logger_status.phase()),
                            view,
                            display,
                            ui_cache,
                            volume_mgr,
                            root_dir,
                            &mut browser,
                            &mut raw_track,
                            &mut track,
                            &mut track_render,
                            &logger_status,
                        );
                    }
                }
                Key::Special(SpecialKey::Left) | Key::Char(',') => {
                    enter_next_view(
                        next_view(*view, NavDirection::Previous, logger_status.phase()),
                        view,
                        display,
                        ui_cache,
                        volume_mgr,
                        root_dir,
                        &mut browser,
                        &mut raw_track,
                        &mut track,
                        &mut track_render,
                        &logger_status,
                    );
                }
                Key::Special(SpecialKey::Right) | Key::Char('/') => {
                    enter_next_view(
                        next_view(*view, NavDirection::Next, logger_status.phase()),
                        view,
                        display,
                        ui_cache,
                        volume_mgr,
                        root_dir,
                        &mut browser,
                        &mut raw_track,
                        &mut track,
                        &mut track_render,
                        &logger_status,
                    );
                }
                Key::Char('r') | Key::Char('R') => {
                    if *view == ViewMode::Track {
                        track.rebuild_from_raw(&raw_track, TRACK_MAX_POINTS.min(512), 0);
                        logger_status.distance_dm =
                            tracklib::estimate_path_distance_dm(&track.points[..track.len]);
                        track_render.invalidate();
                        logger_status.set_sd("Refreshed");
                        if raw_track.overflowed {
                            logger_status.last_error.clear();
                            logger_status.last_error.push_str("raw capped @4096").ok();
                        } else {
                            logger_status.last_error.clear();
                            logger_status.last_error.push_str("--").ok();
                        }
                        info!(
                            "track refreshed from raw points, raw_len={}, simplified_len={}",
                            raw_track.len, track.len
                        );
                    }
                }
                _ => {}
            }
        }

        let snapshot = gps.snapshot();
        logger_status.gps_rx = snapshot.sentence_count;
        logger_status.sequence = snapshot.sequence;
        logger_status.hdop.clear();
        logger_status.hdop.push_str(snapshot.hdop.as_str()).ok();
        logger_status.fix_quality.clear();
        logger_status
            .fix_quality
            .push_str(snapshot.fix_quality.as_str())
            .ok();
        logger_status.fix_type.clear();
        logger_status
            .fix_type
            .push_str(snapshot.fix_type.as_str())
            .ok();

        if logger_status.recording
            && !logger_status.paused
            && let Some(point) = tracklib::parse_track_point(
                &snapshot.latitude,
                &snapshot.longitude,
                &snapshot.speed,
            )
        {
            raw_track.push(point);
            track.push(point, TRACK_TARGET_POINTS, TRACK_SCREEN_MERGE_DISTANCE_PX);
            logger_status.distance_dm =
                tracklib::estimate_path_distance_dm(&track.points[..track.len]);
        }

        if logger_status.recording
            && !logger_status.paused
            && snapshot.sequence != last_sequence
            && Instant::now().saturating_duration_since(last_log)
                >= Duration::from_millis(LOG_INTERVAL_MS)
        {
            last_sequence = snapshot.sequence;
            last_log = Instant::now();
            let mut line = String::<384>::new();
            write_jsonl(&mut line, &snapshot);
            line.push('\n').ok();
            if let Some(file) = active_log_file.as_ref() {
                if let Err(err) = file.write(line.as_bytes()) {
                    warn!("failed to append gps jsonl: {:?}", err);
                    logger_status.set_sd("Write err");
                    logger_status.set_error(err);
                } else {
                    pending_flush = pending_flush.wrapping_add(1);
                    logger_status.written = logger_status.written.wrapping_add(1);
                    logger_status.pending_flush = pending_flush;
                    logger_status.set_sd("Recording");
                    logger_status.last_error.clear();
                    logger_status.last_error.push_str("--").ok();
                    info!(
                        "logged gps seq={} rx={} file={}",
                        snapshot.sequence, snapshot.sentence_count, logger_status.file_name
                    );
                }
            } else {
                logger_status.set_sd("File closed");
                logger_status.last_error.clear();
                logger_status.last_error.push_str("log handle missing").ok();
            }
        }

        if pending_flush >= FLUSH_EVERY_LINES {
            if let Some(file) = active_log_file.as_ref() {
                if let Err(err) = file.flush() {
                    warn!("failed to batch flush gps jsonl: {:?}", err);
                    logger_status.set_sd("Flush err");
                    logger_status.set_error(err);
                } else {
                    pending_flush = 0;
                    logger_status.flushed = logger_status.flushed.wrapping_add(1);
                    logger_status.pending_flush = 0;
                }
            }
        }

        match *view {
            ViewMode::Status => {
                draw_status(display, &logger_status, ui_cache).ok();
            }
            ViewMode::Track => {
                let redraw_due = Instant::now().saturating_duration_since(last_track_draw)
                    >= Duration::from_millis(TRACK_REDRAW_INTERVAL_MS);
                if track.changed && (!track_render.valid || redraw_due) {
                    draw_track(display, &track, &logger_status, &mut track_render).ok();
                    track.changed = false;
                    last_track_draw = Instant::now();
                }
            }
            ViewMode::Files => {
                if browser.dirty {
                    draw_file_browser(display, &browser).ok();
                    browser.dirty = false;
                }
            }
        }
        Timer::after(Duration::from_millis(100)).await;
    }
}

fn next_view(current: ViewMode, _nav: NavDirection, phase: LoggerPhase) -> ViewMode {
    match (phase, current) {
        (LoggerPhase::Idle, ViewMode::Status) => ViewMode::Files,
        (LoggerPhase::Idle, ViewMode::Files) => ViewMode::Status,
        (LoggerPhase::Idle, ViewMode::Track) => ViewMode::Status,
        (LoggerPhase::Recording | LoggerPhase::Paused, ViewMode::Status) => ViewMode::Track,
        (LoggerPhase::Recording | LoggerPhase::Paused, ViewMode::Track) => ViewMode::Status,
        (LoggerPhase::Recording | LoggerPhase::Paused, ViewMode::Files) => ViewMode::Status,
    }
}

#[allow(clippy::too_many_arguments)]
fn enter_next_view<D>(
    target: ViewMode,
    view: &mut ViewMode,
    display: &mut D,
    ui_cache: &mut StatusUiCache,
    volume_mgr: &SdVolumeManager<'_>,
    root_dir: RawDirectory,
    browser: &mut FileBrowserState,
    raw_track: &mut DemoRawTrackState,
    track: &mut DemoTrackState,
    track_render: &mut DemoTrackRenderCache,
    logger_status: &LoggerStatus,
) where
    D: DrawTarget<Color = Rgb565>,
{
    match target {
        ViewMode::Status => enter_status_view(view, display, ui_cache),
        ViewMode::Track => enter_track_view(view, display, track, track_render, logger_status),
        ViewMode::Files => {
            enter_files_view(view, display, volume_mgr, root_dir, browser, raw_track)
        }
    }
}

fn enter_status_view<D>(view: &mut ViewMode, display: &mut D, ui_cache: &mut StatusUiCache)
where
    D: DrawTarget<Color = Rgb565>,
{
    *view = ViewMode::Status;
    ui_cache.clear();
    draw_static_ui(display, *view).ok();
}

fn enter_track_view<D>(
    view: &mut ViewMode,
    display: &mut D,
    track: &mut DemoTrackState,
    track_render: &mut DemoTrackRenderCache,
    logger_status: &LoggerStatus,
) where
    D: DrawTarget<Color = Rgb565>,
{
    if !logger_status.recording {
        return;
    }
    *view = ViewMode::Track;
    draw_static_ui(display, *view).ok();
    track.changed = true;
    track_render.invalidate();
}

fn enter_files_view<D>(
    view: &mut ViewMode,
    display: &mut D,
    volume_mgr: &SdVolumeManager<'_>,
    root_dir: RawDirectory,
    browser: &mut FileBrowserState,
    raw_track: &mut DemoRawTrackState,
) where
    D: DrawTarget<Color = Rgb565>,
{
    *view = ViewMode::Files;
    refresh_file_browser(volume_mgr, root_dir, browser);
    draw_static_ui(display, *view).ok();
    prepare_file_preview_loading(browser);
    draw_file_browser(display, browser).ok();
    refresh_file_preview(volume_mgr, root_dir, browser, raw_track);
}

fn write_jsonl(out: &mut String<384>, snapshot: &gps::GpsSnapshot) {
    let _ = write!(
        out,
        "{{\"utc\":\"{}\",\"status\":\"{}\",\"fix_quality\":\"{}\",\"fix_type\":\"{}\",\"hdop\":\"{}\",\"sats\":\"{}\",\"lat\":\"{}\",\"lon\":\"{}\",\"alt\":\"{}\",\"speed\":\"{}\",\"course\":\"{}\",\"date\":\"{}\",\"rx\":{},\"seq\":{}}}",
        snapshot.utc_time,
        snapshot.status,
        snapshot.fix_quality,
        snapshot.fix_type,
        snapshot.hdop,
        snapshot.satellites,
        snapshot.latitude,
        snapshot.longitude,
        snapshot.altitude,
        snapshot.speed,
        snapshot.course,
        snapshot.date,
        snapshot.sentence_count,
        snapshot.sequence,
    );
}

fn build_gps_log_file_name(sequence: u32) -> String<12> {
    let mut name = String::<12>::new();
    let _ = write!(name, "GPS{:04}.JSL", sequence % 10_000);
    name
}

fn read_gps_sequence(volume_mgr: &SdVolumeManager<'_>, root_dir: RawDirectory) -> u32 {
    let file = match volume_mgr
        .open_file_in_dir(root_dir, GPS_SEQ_FILE, FileMode::ReadOnly)
        .map(|file| file.to_file(volume_mgr))
    {
        Ok(file) => file,
        Err(_) => return 1,
    };
    let mut buf = [0u8; 16];
    let len = match file.read(&mut buf) {
        Ok(len) => len,
        Err(_) => return 1,
    };
    parse_decimal_u32(&buf[..len]).unwrap_or(1).max(1)
}

fn write_gps_sequence(volume_mgr: &SdVolumeManager<'_>, root_dir: RawDirectory, next: u32) {
    let Ok(file) = volume_mgr
        .open_file_in_dir(root_dir, GPS_SEQ_FILE, FileMode::ReadWriteCreateOrTruncate)
        .map(|file| file.to_file(volume_mgr))
    else {
        return;
    };
    let mut buf = String::<16>::new();
    let _ = write!(buf, "{}", next);
    file.write(buf.as_bytes()).ok();
    file.flush().ok();
}

fn parse_decimal_u32(bytes: &[u8]) -> Option<u32> {
    let mut value = 0u32;
    let mut seen_digit = false;
    for &byte in bytes {
        if byte.is_ascii_digit() {
            value = value.checked_mul(10)?.checked_add(u32::from(byte - b'0'))?;
            seen_digit = true;
        }
    }
    seen_digit.then_some(value)
}

fn refresh_file_browser(
    volume_mgr: &SdVolumeManager<'_>,
    root_dir: RawDirectory,
    browser: &mut FileBrowserState,
) {
    let previous_name = browser.selected_file().map(|entry| entry.name.clone());
    browser.files.clear();

    let _ = volume_mgr.iterate_dir(root_dir, |entry| {
        if entry.attributes.is_directory() {
            return;
        }
        let mut name = String::<12>::new();
        let _ = write!(name, "{}", entry.name);
        if !is_gps_log_name(name.as_str()) {
            return;
        }
        let _ = browser.files.push(LogFileEntry {
            name,
            size: entry.size,
        });
    });

    sort_log_files(&mut browser.files);

    browser.selected = 0;
    if let Some(name) = previous_name {
        for (index, entry) in browser.files.iter().enumerate() {
            if entry.name == name {
                browser.selected = index;
                break;
            }
        }
    }
    browser.sync_scroll();
    browser.dirty = true;
}

fn select_file_by_name(browser: &mut FileBrowserState, name: &str) {
    for (index, entry) in browser.files.iter().enumerate() {
        if entry.name.as_str() == name {
            browser.selected = index;
            browser.sync_scroll();
            browser.dirty = true;
            break;
        }
    }
}

fn prepare_file_preview_loading(browser: &mut FileBrowserState) {
    browser.preview = FilePreviewState::new();
    let Some(entry) = browser.selected_file().cloned() else {
        browser.preview.set_status("No GPS logs");
        browser.preview.info_a.clear();
        browser.preview.info_a.push_str("Record first").ok();
        browser.preview.set_summary("No GPS log files");
        browser.dirty = true;
        return;
    };

    browser.preview.file_name = entry.name.clone();
    browser.preview.set_status("Loading");
    browser.preview.info_a.clear();
    let _ = write!(browser.preview.info_a, "size:{}", format_kib(entry.size));
    browser.preview.info_b.clear();
    browser.preview.info_b.push_str("loading preview").ok();
    browser.preview.info_c.clear();
    browser.preview.info_c.push_str("please wait").ok();
    browser.preview.set_summary("Loading preview...");
    browser.dirty = true;
}

fn is_gps_log_name(name: &str) -> bool {
    if !name.starts_with("GPS") {
        return false;
    }
    name.ends_with(".JSL") || name.ends_with("JSL")
}

fn sort_log_files(files: &mut Vec<LogFileEntry, FILE_LIST_MAX>) {
    let len = files.len();
    for i in 1..len {
        let mut j = i;
        while j > 0 && files[j - 1].name.as_str() < files[j].name.as_str() {
            files.swap(j - 1, j);
            j -= 1;
        }
    }
}

fn refresh_file_preview(
    volume_mgr: &SdVolumeManager<'_>,
    root_dir: RawDirectory,
    browser: &mut FileBrowserState,
    raw: &mut DemoRawTrackState,
) {
    browser.preview = FilePreviewState::new();
    let Some(entry) = browser.selected_file().cloned() else {
        browser.preview.set_status("No GPS logs");
        browser.preview.info_a.clear();
        browser.preview.info_a.push_str("Record first").ok();
        browser.preview.set_summary("No GPS log files");
        browser.dirty = true;
        return;
    };

    browser.preview.file_name = entry.name.clone();
    browser.preview.set_status("Loading");
    browser.dirty = true;

    let file = match volume_mgr
        .open_file_in_dir(root_dir, entry.name.as_str(), FileMode::ReadOnly)
        .map(|file| file.to_file(volume_mgr))
    {
        Ok(file) => file,
        Err(err) => {
            browser.preview.set_status("Open err");
            browser.preview.info_a.clear();
            let _ = write!(browser.preview.info_a, "{:?}", err);
            return;
        }
    };

    raw.clear();
    let mut chunk = [0u8; FILE_PREVIEW_BUF];
    let mut line = String::<FILE_PREVIEW_LINE>::new();
    let mut line_count = 0u32;
    let mut fix_count = 0u32;
    let mut first_utc = String::<12>::new();
    let mut last_utc = String::<12>::new();

    loop {
        let read_len = match file.read(&mut chunk) {
            Ok(len) => len,
            Err(err) => {
                browser.preview.set_status("Read err");
                browser.preview.info_a.clear();
                let _ = write!(browser.preview.info_a, "{:?}", err);
                browser.dirty = true;
                return;
            }
        };
        if read_len == 0 {
            break;
        }

        for &byte in &chunk[..read_len] {
            if byte == b'\n' {
                consume_preview_line(
                    line.as_str(),
                    raw,
                    &mut line_count,
                    &mut fix_count,
                    &mut first_utc,
                    &mut last_utc,
                );
                line.clear();
                continue;
            }
            if byte == b'\r' {
                continue;
            }
            if line.len() + 1 < FILE_PREVIEW_LINE {
                line.push(byte as char).ok();
            }
        }
    }

    if !line.is_empty() {
        consume_preview_line(
            line.as_str(),
            raw,
            &mut line_count,
            &mut fix_count,
            &mut first_utc,
            &mut last_utc,
        );
    }

    browser
        .preview
        .track
        .rebuild_from_raw(raw, TRACK_MAX_POINTS.min(512), 0);
    browser.preview.distance_dm = tracklib::estimate_path_distance_dm(
        &browser.preview.track.points[..browser.preview.track.len],
    );
    browser.preview.loaded = true;
    browser.preview.set_status("Preview ready");
    browser.preview.info_a.clear();
    let _ = write!(
        browser.preview.info_a,
        "size:{} lines:{}",
        format_kib(entry.size),
        line_count
    );
    browser.preview.info_b.clear();
    let _ = write!(
        browser.preview.info_b,
        "fix:{} pts:{}",
        fix_count, browser.preview.track.len
    );
    browser.preview.info_c.clear();
    if !first_utc.is_empty() || !last_utc.is_empty() {
        let _ = write!(browser.preview.info_c, "{} -> {}", first_utc, last_utc);
    } else {
        browser.preview.info_c.push_str("no utc range").ok();
    }
    let mut summary = String::<80>::new();
    let _ = write!(
        summary,
        "{}  {}Lines {}->{}",
        format_kib(entry.size),
        line_count,
        if first_utc.is_empty() {
            "--:--:--"
        } else {
            first_utc.as_str()
        },
        if last_utc.is_empty() {
            "--:--:--"
        } else {
            last_utc.as_str()
        }
    );
    browser.preview.set_summary(summary.as_str());
    browser.dirty = true;
}

fn consume_preview_line(
    line: &str,
    raw: &mut DemoRawTrackState,
    line_count: &mut u32,
    fix_count: &mut u32,
    first_utc: &mut String<12>,
    last_utc: &mut String<12>,
) {
    if line.is_empty() {
        return;
    }
    *line_count = line_count.wrapping_add(1);
    if let Some(utc) = extract_json_field(line, "utc") {
        if first_utc.is_empty() {
            first_utc.push_str(utc).ok();
        }
        last_utc.clear();
        last_utc.push_str(utc).ok();
    }
    if let Some(status) = extract_json_field(line, "status")
        && status.starts_with("FIX")
    {
        *fix_count = fix_count.wrapping_add(1);
    }
    if let (Some(lat), Some(lon)) = (
        extract_json_field(line, "lat"),
        extract_json_field(line, "lon"),
    ) {
        let speed = extract_json_field(line, "speed").unwrap_or("--");
        if let Some(point) = tracklib::parse_track_point(lat, lon, speed) {
            raw.push(point);
        }
    }
}

fn extract_json_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let mut pattern = String::<24>::new();
    let _ = write!(pattern, "\"{}\":\"", key);
    let start = line.find(pattern.as_str())?;
    let tail = &line[start + pattern.len()..];
    let end = tail.find('"')?;
    Some(&tail[..end])
}

fn format_kib(bytes: u32) -> String<16> {
    let mut out = String::<16>::new();
    let whole = bytes / 1024;
    let frac = ((bytes % 1024) * 10) / 1024;
    let _ = write!(out, "{}.{}K", whole, frac);
    out
}

fn format_distance(distance_dm: u32) -> String<16> {
    let mut out = String::<16>::new();
    if distance_dm >= 10_000 {
        let whole = distance_dm / 10_000;
        let frac = (distance_dm % 10_000) / 100;
        let _ = write!(out, "{}.{:02}km", whole, frac);
    } else {
        let whole = distance_dm / 10;
        let frac = distance_dm % 10;
        let _ = write!(out, "{}.{}m", whole, frac);
    }
    out
}

fn draw_status<D>(
    display: &mut D,
    status: &LoggerStatus,
    cache: &mut StatusUiCache,
) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let body_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(25, 55, 31));
    let warn_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(31, 42, 8));
    let panel = Rgb565::new(3, 14, 20);

    let mut line = String::<48>::new();
    let mode = if status.recording {
        if status.paused { "PAUSED" } else { "REC" }
    } else {
        "IDLE"
    };
    let _ = write!(line, "SD: {}  mode:{}", status.sd, mode);
    draw_line_if_changed(
        display,
        &mut cache.sd,
        line.as_str(),
        Point::new(16, 50),
        body_style,
        panel,
    )?;

    line.clear();
    let _ = write!(line, "GPS rx:{} seq:{}", status.gps_rx, status.sequence);
    draw_line_if_changed(
        display,
        &mut cache.gps,
        line.as_str(),
        Point::new(16, 64),
        body_style,
        panel,
    )?;

    line.clear();
    let _ = write!(line, "file:{} lines:{}", status.file_name, status.written);
    draw_line_if_changed(
        display,
        &mut cache.jsonl,
        line.as_str(),
        Point::new(16, 78),
        body_style,
        panel,
    )?;

    line.clear();
    let _ = write!(
        line,
        "dist:{} fl:{} pd:{}",
        format_distance(status.distance_dm),
        status.flushed,
        status.pending_flush
    );
    draw_line_if_changed(
        display,
        &mut cache.flush,
        line.as_str(),
        Point::new(16, 92),
        body_style,
        panel,
    )?;

    line.clear();
    let _ = write!(
        line,
        "fixq:{} type:{} hdop:{}",
        status.fix_quality, status.fix_type, status.hdop
    );
    draw_line_if_changed(
        display,
        &mut cache.quality,
        line.as_str(),
        Point::new(16, 106),
        body_style,
        panel,
    )?;

    let error = fit_text::<STATUS_MAX_CHARS>(status.last_error.as_str());
    draw_line_if_changed(
        display,
        &mut cache.error,
        error.as_str(),
        Point::new(16, 120),
        warn_style,
        panel,
    )?;
    Ok(())
}

fn draw_static_ui<D>(display: &mut D, view: ViewMode) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let title_style = MonoTextStyle::new(&FONT_10X20, Rgb565::WHITE);
    let files_title_style = MonoTextStyle::new(&FONT_8X13, Rgb565::WHITE);
    let dim_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(13, 28, 24));
    let bg = Rgb565::new(1, 6, 10);
    let panel = Rgb565::new(3, 14, 20);
    let stroke = Rgb565::new(7, 30, 36);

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
    match view {
        ViewMode::Status => {
            Text::new("GPS SD LOGGER", Point::new(16, 30), title_style).draw(display)?;
            Text::new("Enter start/stop  P pause", Point::new(16, 108), dim_style).draw(display)?;
            Text::new("Down track while rec", Point::new(118, 108), dim_style).draw(display)?;
        }
        ViewMode::Track => {
            let _ = title_style;
            let _ = dim_style;
        }
        ViewMode::Files => {
            Text::new("GPS FILES", Point::new(12, 18), files_title_style).draw(display)?;
            Line::new(Point::new(10, 22), Point::new(84, 22))
                .into_styled(PrimitiveStyle::with_stroke(Rgb565::WHITE, 2))
                .draw(display)?;
        }
    }
    Ok(())
}

fn draw_file_browser<D>(display: &mut D, browser: &FileBrowserState) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let panel = Rgb565::new(3, 14, 20);
    let stroke = Rgb565::new(7, 30, 36);
    let dim = MonoTextStyle::new(&FONT_6X10, Rgb565::new(13, 28, 24));
    let text = MonoTextStyle::new(&FONT_6X10, Rgb565::new(25, 55, 31));
    let sel = MonoTextStyle::new(&FONT_6X10, Rgb565::WHITE);

    Rectangle::new(Point::new(8, 24), Size::new(224, 106))
        .into_styled(PrimitiveStyleBuilder::new().fill_color(panel).build())
        .draw(display)?;
    FILE_LIST_RECT
        .into_styled(
            PrimitiveStyleBuilder::new()
                .stroke_color(stroke)
                .stroke_width(1)
                .build(),
        )
        .draw(display)?;
    FILE_PREVIEW_RECT
        .into_styled(
            PrimitiveStyleBuilder::new()
                .stroke_color(stroke)
                .stroke_width(1)
                .build(),
        )
        .draw(display)?;

    for row in 0..FILE_LIST_VISIBLE {
        let index = browser.scroll + row;
        let y = FILE_LIST_RECT.top_left.y + 11 + (row as i32 * 11);
        if let Some(entry) = browser.files.get(index) {
            if index == browser.selected {
                Rectangle::new(
                    Point::new(FILE_LIST_RECT.top_left.x + 2, y - 9),
                    Size::new(FILE_LIST_RECT.size.width - 4, 11),
                )
                .into_styled(PrimitiveStyle::with_fill(Rgb565::new(6, 24, 30)))
                .draw(display)?;
            }
            Text::new(
                fit_text::<13>(entry.name.as_str()).as_str(),
                Point::new(FILE_LIST_RECT.top_left.x + 6, y),
                if index == browser.selected { sel } else { text },
            )
            .draw(display)?;
        }
    }

    if browser.files.is_empty() {
        Text::new("No GPS logs", Point::new(16, 52), dim).draw(display)?;
    }

    draw_preview_track(display, &browser.preview)?;

    if browser.selected_file().is_some() {
        let mut dist_line = String::<20>::new();
        if browser.preview.loaded {
            let _ = write!(
                dist_line,
                "dist {}",
                format_distance(browser.preview.distance_dm)
            );
        } else {
            dist_line.push_str("dist -.-").ok();
        }
        Text::new(dist_line.as_str(), Point::new(18, 114), dim).draw(display)?;
    }

    Rectangle::new(Point::new(8, 119), Size::new(224, 10))
        .into_styled(PrimitiveStyle::with_fill(panel))
        .draw(display)?;
    let summary = fit_text::<35>(browser.preview.summary.as_str());
    Text::new(summary.as_str(), Point::new(12, 127), dim).draw(display)?;
    if browser.confirm_delete {
        draw_delete_confirm(display, browser)?;
    }
    Ok(())
}

fn draw_track<D>(
    display: &mut D,
    track: &DemoTrackState,
    status: &LoggerStatus,
    cache: &mut DemoTrackRenderCache,
) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let current = Rgb565::WHITE;
    let title_style = MonoTextStyle::new(&FONT_8X13, Rgb565::WHITE);
    let body_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(25, 55, 31));
    let dim_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(13, 28, 24));
    let panel = Rgb565::new(3, 14, 20);

    if track.len == 0 {
        redraw_track_frame(display, track, cache)?;
    } else {
        let bounds = track.padded_bounds().unwrap_or((0, 1, 0, 1));
        let can_incremental = cache.valid
            && cache.bounds == Some(bounds)
            && cache.rendered_len + 1 == track.len
            && cache.last_screen.is_some();

        if can_incremental {
            let previous = cache.last_screen.unwrap_or(Point::new(0, 0));
            let previous_point = track.points[track.len - 2];
            let next_point = track.points[track.len - 1];
            let next = tracklib::map_track_point_into_rect(
                track.points[track.len - 1],
                bounds,
                TRACK_RECT,
            );
            let segment_color = speed_color(next_point.speed_kmh_tenths);
            draw_track_segment_into_frame(previous, next, segment_color, current);
            Line::new(previous, next)
                .into_styled(PrimitiveStyle::with_stroke(segment_color, 2))
                .draw(display)?;
            Circle::new(previous - Size::new(3, 3), 7)
                .into_styled(PrimitiveStyle::with_fill(speed_color(
                    previous_point.speed_kmh_tenths,
                )))
                .draw(display)?;
            Circle::new(next - Size::new(3, 3), 7)
                .into_styled(PrimitiveStyle::with_fill(current))
                .draw(display)?;
            cache.rendered_len = track.len;
            cache.last_screen = Some(next);
        } else {
            redraw_track_frame(display, track, cache)?;
        }
    }

    Rectangle::new(Point::new(8, 6), Size::new(64, 124))
        .into_styled(PrimitiveStyleBuilder::new().fill_color(panel).build())
        .draw(display)?;

    let mode = if status.recording {
        if status.paused { "PAUSED" } else { "REC" }
    } else {
        "IDLE"
    };
    Text::new("TRACK", Point::new(12, 18), title_style).draw(display)?;
    Line::new(Point::new(10, 22), Point::new(52, 22))
        .into_styled(PrimitiveStyle::with_stroke(Rgb565::WHITE, 2))
        .draw(display)?;
    let mut mode_line = String::<24>::new();
    let _ = write!(mode_line, "{}", mode);
    Text::new(mode_line.as_str(), Point::new(14, 38), body_style).draw(display)?;

    let mut line = String::<24>::new();
    Text::new("pts", Point::new(14, 52), body_style).draw(display)?;
    let _ = write!(line, "{:>4}", track.len);
    Text::new(line.as_str(), Point::new(38, 52), body_style).draw(display)?;
    line.clear();
    Text::new("in", Point::new(14, 66), body_style).draw(display)?;
    let _ = write!(line, "{:>6}", track.input_count);
    Text::new(line.as_str(), Point::new(26, 66), body_style).draw(display)?;
    line.clear();
    Text::new("cmp", Point::new(14, 80), body_style).draw(display)?;
    let _ = write!(line, "{:>5}", track.compressed_count);
    Text::new(line.as_str(), Point::new(32, 80), body_style).draw(display)?;
    line.clear();
    let _ = write!(line, "{:>8}", format_distance(status.distance_dm));
    Text::new(line.as_str(), Point::new(14, 94), body_style).draw(display)?;
    draw_speed_legend(display, body_style, dim_style)?;
    Ok(())
}

fn redraw_track_frame<D>(
    display: &mut D,
    track: &DemoTrackState,
    cache: &mut DemoTrackRenderCache,
) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let pixels = unsafe { &mut *core::ptr::addr_of_mut!(TRACK_FB) };
    let previous = unsafe { &mut *core::ptr::addr_of_mut!(TRACK_FB_PREV) };
    let force_full = !cache.valid;
    draw_track_frame(pixels, track);
    let mut dirty = force_full.then_some((0usize, 0usize, TRACK_FB_W - 1, TRACK_FB_H - 1));
    if !force_full {
        for y in 0..TRACK_FB_H {
            for x in 0..TRACK_FB_W {
                let index = y * TRACK_FB_W + x;
                if pixels[index] == previous[index] {
                    continue;
                }
                dirty = Some(match dirty {
                    Some((min_x, min_y, max_x, max_y)) => {
                        (min_x.min(x), min_y.min(y), max_x.max(x), max_y.max(y))
                    }
                    None => (x, y, x, y),
                });
            }
        }
    }
    if let Some((min_x, min_y, max_x, max_y)) = dirty {
        let rect = Rectangle::new(
            Point::new(
                TRACK_RECT.top_left.x + min_x as i32,
                TRACK_RECT.top_left.y + min_y as i32,
            ),
            Size::new((max_x - min_x + 1) as u32, (max_y - min_y + 1) as u32),
        );
        let iter = pixels
            .chunks(TRACK_FB_W)
            .skip(min_y)
            .take(max_y - min_y + 1)
            .flat_map(|row| row[min_x..=max_x].iter().copied());
        display.fill_contiguous(&rect, iter)?;
        previous.copy_from_slice(pixels);
    }

    if track.len > 0 {
        let bounds = track.padded_bounds().unwrap_or((0, 1, 0, 1));
        cache.bounds = Some(bounds);
        cache.rendered_len = track.len;
        cache.last_screen = Some(tracklib::map_track_point_into_rect(
            track.points[track.len - 1],
            bounds,
            TRACK_RECT,
        ));
        cache.valid = true;
    } else {
        cache.invalidate();
        cache.valid = true;
    }
    Ok(())
}

fn draw_track_frame(pixels: &mut [Rgb565], track: &DemoTrackState) {
    let panel = Rgb565::new(3, 14, 20);
    let grid = Rgb565::new(6, 24, 30);
    let current = Rgb565::WHITE;
    let dim_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(13, 28, 24));
    let mut frame = TrackFrameBuffer { pixels };

    frame.pixels.fill(panel);
    Rectangle::new(
        Point::new(0, 0),
        Size::new(TRACK_FB_W as u32, TRACK_FB_H as u32),
    )
    .into_styled(
        PrimitiveStyleBuilder::new()
            .stroke_color(grid)
            .stroke_width(1)
            .build(),
    )
    .draw(&mut frame)
    .ok();
    let mid_y = (TRACK_FB_H as i32) / 2;
    let mid_x = (TRACK_FB_W as i32) / 2;
    Line::new(
        Point::new(0, mid_y),
        Point::new(TRACK_FB_W as i32 - 1, mid_y),
    )
    .into_styled(PrimitiveStyle::with_stroke(grid, 1))
    .draw(&mut frame)
    .ok();
    Line::new(
        Point::new(mid_x, 0),
        Point::new(mid_x, TRACK_FB_H as i32 - 1),
    )
    .into_styled(PrimitiveStyle::with_stroke(grid, 1))
    .draw(&mut frame)
    .ok();

    if track.len == 0 {
        Text::new("No fix points yet", Point::new(24, mid_y + 14), dim_style)
            .draw(&mut frame)
            .ok();
        return;
    }

    let bounds = track.padded_bounds().unwrap_or((0, 1, 0, 1));
    let frame_rect = Rectangle::new(
        Point::zero(),
        Size::new(TRACK_FB_W as u32, TRACK_FB_H as u32),
    );
    let mut previous = tracklib::map_track_point_into_rect(track.points[0], bounds, frame_rect);
    for point in track.points[1..track.len].iter().copied() {
        let next = tracklib::map_track_point_into_rect(point, bounds, frame_rect);
        Line::new(previous, next)
            .into_styled(PrimitiveStyle::with_stroke(
                speed_color(point.speed_kmh_tenths),
                2,
            ))
            .draw(&mut frame)
            .ok();
        previous = next;
    }

    Circle::new(previous - Size::new(3, 3), 7)
        .into_styled(PrimitiveStyle::with_fill(current))
        .draw(&mut frame)
        .ok();
}

fn draw_track_segment_into_frame(previous: Point, next: Point, path: Rgb565, current: Rgb565) {
    let pixels = unsafe { &mut *core::ptr::addr_of_mut!(TRACK_FB) };
    let mut frame = TrackFrameBuffer { pixels };
    let previous = Point::new(
        previous.x - TRACK_RECT.top_left.x,
        previous.y - TRACK_RECT.top_left.y,
    );
    let next = Point::new(
        next.x - TRACK_RECT.top_left.x,
        next.y - TRACK_RECT.top_left.y,
    );
    Line::new(previous, next)
        .into_styled(PrimitiveStyle::with_stroke(path, 2))
        .draw(&mut frame)
        .ok();
    Circle::new(previous - Size::new(3, 3), 7)
        .into_styled(PrimitiveStyle::with_fill(path))
        .draw(&mut frame)
        .ok();
    Circle::new(next - Size::new(3, 3), 7)
        .into_styled(PrimitiveStyle::with_fill(current))
        .draw(&mut frame)
        .ok();
}

fn draw_preview_track<D>(display: &mut D, preview: &FilePreviewState) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let panel = Rgb565::new(3, 14, 20);
    let grid = Rgb565::new(4, 18, 24);
    let current = Rgb565::WHITE;
    let dim_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(13, 28, 24));

    Rectangle::new(
        Point::new(
            FILE_PREVIEW_RECT.top_left.x + 1,
            FILE_PREVIEW_RECT.top_left.y + 1,
        ),
        Size::new(
            FILE_PREVIEW_RECT.size.width - 2,
            FILE_PREVIEW_RECT.size.height - 2,
        ),
    )
    .into_styled(PrimitiveStyle::with_fill(panel))
    .draw(display)?;

    let mid_y = FILE_PREVIEW_RECT.top_left.y + (FILE_PREVIEW_RECT.size.height as i32 / 2);
    let mid_x = FILE_PREVIEW_RECT.top_left.x + (FILE_PREVIEW_RECT.size.width as i32 / 2);
    Line::new(
        Point::new(FILE_PREVIEW_RECT.top_left.x + 1, mid_y),
        Point::new(
            FILE_PREVIEW_RECT.top_left.x + FILE_PREVIEW_RECT.size.width as i32 - 2,
            mid_y,
        ),
    )
    .into_styled(PrimitiveStyle::with_stroke(grid, 1))
    .draw(display)?;
    Line::new(
        Point::new(mid_x, FILE_PREVIEW_RECT.top_left.y + 1),
        Point::new(
            mid_x,
            FILE_PREVIEW_RECT.top_left.y + FILE_PREVIEW_RECT.size.height as i32 - 2,
        ),
    )
    .into_styled(PrimitiveStyle::with_stroke(grid, 1))
    .draw(display)?;

    if !preview.loaded {
        let cx = FILE_PREVIEW_RECT.top_left.x + (FILE_PREVIEW_RECT.size.width as i32 / 2);
        let cy = FILE_PREVIEW_RECT.top_left.y + (FILE_PREVIEW_RECT.size.height as i32 / 2);
        let label = if preview.status.as_str() == "Loading" {
            "Loading..."
        } else {
            preview.status.as_str()
        };
        Text::new(label, Point::new(cx - 27, cy + 14), dim_style).draw(display)?;
        return Ok(());
    }

    let track = &preview.track;
    if track.len == 0 {
        Text::new("No points", Point::new(132, 78), dim_style).draw(display)?;
        return Ok(());
    }

    let bounds = track.padded_bounds().unwrap_or((0, 1, 0, 1));
    let mut previous =
        tracklib::map_track_point_into_rect(track.points[0], bounds, FILE_PREVIEW_RECT);
    for point in track.points[1..track.len].iter().copied() {
        let next = tracklib::map_track_point_into_rect(point, bounds, FILE_PREVIEW_RECT);
        Line::new(previous, next)
            .into_styled(PrimitiveStyle::with_stroke(
                speed_color(point.speed_kmh_tenths),
                1,
            ))
            .draw(display)?;
        previous = next;
    }
    Circle::new(previous - Size::new(2, 2), 5)
        .into_styled(PrimitiveStyle::with_fill(current))
        .draw(display)?;
    Ok(())
}

fn draw_delete_confirm<D>(display: &mut D, browser: &FileBrowserState) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let panel = Rgb565::new(4, 16, 22);
    let stroke = Rgb565::new(20, 42, 48);
    let title = MonoTextStyle::new(&FONT_8X13, Rgb565::WHITE);
    let body = MonoTextStyle::new(&FONT_6X10, Rgb565::new(25, 55, 31));
    let rect = Rectangle::new(Point::new(54, 42), Size::new(132, 44));
    rect.into_styled(
        PrimitiveStyleBuilder::new()
            .fill_color(panel)
            .stroke_color(stroke)
            .stroke_width(1)
            .build(),
    )
    .draw(display)?;
    Text::new("Delete file?", Point::new(66, 58), title).draw(display)?;
    if let Some(entry) = browser.selected_file() {
        Text::new(
            fit_text::<18>(entry.name.as_str()).as_str(),
            Point::new(66, 70),
            body,
        )
        .draw(display)?;
    }
    Text::new("Enter yes  Esc no", Point::new(66, 82), body).draw(display)?;
    Ok(())
}

fn speed_color(speed_kmh_tenths: u16) -> Rgb565 {
    match speed_kmh_tenths {
        0..=20 => Rgb565::new(3, 20, 31),
        21..=60 => Rgb565::new(0, 45, 24),
        61..=150 => Rgb565::new(18, 58, 0),
        151..=300 => Rgb565::new(31, 40, 0),
        _ => Rgb565::new(31, 8, 4),
    }
}

fn draw_speed_legend<D>(
    display: &mut D,
    body_style: MonoTextStyle<'_, Rgb565>,
    dim_style: MonoTextStyle<'_, Rgb565>,
) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    Text::new("spd", Point::new(14, 106), dim_style).draw(display)?;
    let items = [
        ("S", speed_color(10)),
        ("W", speed_color(40)),
        ("R", speed_color(100)),
        ("F", speed_color(220)),
    ];
    for (index, (label, color)) in items.into_iter().enumerate() {
        let col = (index % 2) as i32;
        let row = (index / 2) as i32;
        let x = 14 + col * 22;
        let y = 116 + row * 8;
        Rectangle::new(Point::new(x, y - 7), Size::new(6, 6))
            .into_styled(PrimitiveStyle::with_fill(color))
            .draw(display)?;
        Text::new(label, Point::new(x + 10, y), body_style).draw(display)?;
    }
    Ok(())
}

fn draw_line_if_changed<D>(
    display: &mut D,
    old: &mut String<48>,
    new_text: &str,
    origin: Point,
    style: MonoTextStyle<'_, Rgb565>,
    bg: Rgb565,
) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let next = fit_text::<STATUS_MAX_CHARS>(new_text);
    if old.as_str() == next.as_str() {
        return Ok(());
    }

    Rectangle::new(
        Point::new(origin.x - 2, origin.y - 10),
        Size::new(TEXT_LINE_W, TEXT_LINE_H),
    )
    .into_styled(PrimitiveStyleBuilder::new().fill_color(bg).build())
    .draw(display)?;
    Text::new(next.as_str(), origin, style).draw(display)?;

    old.clear();
    old.push_str(next.as_str()).ok();
    Ok(())
}

fn fit_text<const N: usize>(text: &str) -> String<N> {
    let mut out = String::new();
    for ch in text.chars().take(N.saturating_sub(1)) {
        out.push(ch).ok();
    }
    if text.chars().count() >= N {
        out.push('~').ok();
    }
    out
}
