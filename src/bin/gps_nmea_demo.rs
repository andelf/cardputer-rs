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
    battery::{battery_level_percent_from_mv, battery_voltage_mv_from_adc_mv},
    board::pins,
    display::build_cardputer_display,
    init_logging,
    keyboard::{Key, SpecialKey, Tca8418Keyboard},
};
use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, Timer};
use embedded_graphics::{
    mono_font::{
        MonoTextStyle, MonoTextStyleBuilder, ascii::FONT_6X10, ascii::FONT_8X13, ascii::FONT_10X20,
    },
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{PrimitiveStyle, PrimitiveStyleBuilder, Rectangle},
    text::Text,
};
use esp_backtrace as _;
use esp_hal::{
    Blocking,
    analog::adc::{Adc, AdcCalCurve, AdcConfig, Attenuation},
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
    uart::{self, Config as UartConfig, DataBits, Parity, RxConfig, RxError, StopBits, Uart},
};
use gps::spawn_uhci_service;
use heapless::String;
use log::{info, warn};

const SCREEN_W: i32 = 240;
const SCREEN_H: i32 = 135;
const RAW_LINE_CAPACITY: usize = 48;
const GPS_BAUD: u32 = 115_200;
const REDRAW_INTERVAL_MS: u64 = 1_000;
const BATTERY_READ_INTERVAL_MS: u64 = 1_000;
const SCREEN_W_USIZE: usize = 240;
const SCREEN_H_USIZE: usize = 135;
const DISPLAY_CHUNK_ROWS: usize = 34;

static mut SCREEN_FB: [Rgb565; SCREEN_W_USIZE * SCREEN_H_USIZE] =
    [Rgb565::BLACK; SCREEN_W_USIZE * SCREEN_H_USIZE];

esp_bootloader_esp_idf::esp_app_desc!();

#[derive(Clone, Copy, Eq, PartialEq)]
enum ViewMode {
    Overview,
    Raw,
    Info,
}

struct DemoState {
    sentence_kind: String<8>,
    status: String<24>,
    utc_time: String<16>,
    satellites: String<8>,
    altitude: String<20>,
    speed: String<16>,
    course: String<16>,
    date: String<16>,
    latitude: String<24>,
    longitude: String<24>,
    raw_line: String<RAW_LINE_CAPACITY>,
    overflow_count: u32,
    sentence_count: u32,
    battery_percent: u8,
    hint: String<32>,
    hold_raw: bool,
    view: ViewMode,
    frame_count: u32,
}

struct FrameBuffer<'a> {
    pixels: &'a mut [Rgb565],
    width: usize,
    height: usize,
}

impl<'a> FrameBuffer<'a> {
    fn new(pixels: &'a mut [Rgb565], width: usize, height: usize) -> Self {
        Self {
            pixels,
            width,
            height,
        }
    }
}

impl OriginDimensions for FrameBuffer<'_> {
    fn size(&self) -> Size {
        Size::new(self.width as u32, self.height as u32)
    }
}

impl DrawTarget for FrameBuffer<'_> {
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
            if x >= self.width || y >= self.height {
                continue;
            }
            self.pixels[y * self.width + x] = color;
        }
        Ok(())
    }

    fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
        self.pixels.fill(color);
        Ok(())
    }
}

impl DemoState {
    fn new() -> Self {
        let mut state = Self {
            sentence_kind: String::new(),
            status: String::new(),
            utc_time: String::new(),
            satellites: String::new(),
            altitude: String::new(),
            speed: String::new(),
            course: String::new(),
            date: String::new(),
            latitude: String::new(),
            longitude: String::new(),
            raw_line: String::new(),
            overflow_count: 0,
            sentence_count: 0,
            battery_percent: 0,
            hint: String::new(),
            hold_raw: false,
            view: ViewMode::Overview,
            frame_count: 0,
        };
        state.status.push_str("WAIT GPS").ok();
        state.satellites.push_str("--").ok();
        state.altitude.push_str("--").ok();
        state.speed.push_str("--").ok();
        state.course.push_str("--").ok();
        state.date.push_str("--/--/--").ok();
        state.latitude.push_str("--").ok();
        state.longitude.push_str("--").ok();
        state.utc_time.push_str("--:--:--").ok();
        state.hint.push_str("Arrows view").ok();
        state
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

    let _backlight = Output::new(peripherals.GPIO38, Level::High, OutputConfig::default());
    let rst = Output::new(peripherals.GPIO33, Level::High, OutputConfig::default());
    let dc = Output::new(peripherals.GPIO34, Level::Low, OutputConfig::default());
    let cs = Output::new(peripherals.GPIO37, Level::Low, OutputConfig::default());

    let spi: Spi<'_, Blocking> = Spi::new(
        peripherals.SPI3,
        SpiConfig::default()
            .with_frequency(Rate::from_mhz(40))
            .with_mode(Mode::_0),
    )
    .expect("failed to create SPI3")
    .with_sck(peripherals.GPIO36)
    .with_mosi(peripherals.GPIO35);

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
    let gps = spawn_uhci_service(&spawner, uhci, dma_rx);

    let mut adc_config = AdcConfig::new();
    let mut battery_pin =
        adc_config.enable_pin_with_cal::<_, AdcCalCurve<_>>(peripherals.GPIO10, Attenuation::_11dB);
    let mut adc1 = Adc::new(peripherals.ADC1, adc_config);

    let i2c = I2c::new(
        peripherals.I2C0,
        I2cConfig::default().with_frequency(Rate::from_khz(100)),
    )
    .expect("failed to create I2C0")
    .with_sda(peripherals.GPIO8)
    .with_scl(peripherals.GPIO9);
    let mut keyboard = Tca8418Keyboard::new(i2c);
    keyboard.init().expect("failed to init keyboard");

    let mut delay = Delay::new();
    let mut display_buf = [0u8; 512];
    let mut display = build_cardputer_display(spi, dc, cs, rst, &mut display_buf, &mut delay)
        .expect("failed to init shared Cardputer display");

    info!(
        "gps demo init done, tx={} rx={} baud={} i2c(sda={} scl={})",
        pins::GPS_TX,
        pins::GPS_RX,
        GPS_BAUD,
        pins::I2C_SDA,
        pins::I2C_SCL,
    );

    let mut state = DemoState::new();
    let adc_mv = adc1.read_blocking(&mut battery_pin);
    state.battery_percent = battery_level_percent_from_mv(battery_voltage_mv_from_adc_mv(adc_mv));
    draw_screen(&mut display, &state)
        .await
        .expect("failed to draw initial GPS screen");

    let mut ui_dirty = false;
    let mut last_draw = Instant::now();
    let mut last_battery_read = Instant::now();
    let mut last_seen_sequence = 0u32;

    loop {
        let mut changed = false;
        let snapshot = gps.snapshot();
        if snapshot.sequence != last_seen_sequence {
            last_seen_sequence = snapshot.sequence;
            state.sentence_kind = snapshot.sentence_kind.clone();
            state.status = snapshot.status.clone();
            state.utc_time = snapshot.utc_time.clone();
            state.satellites = snapshot.satellites.clone();
            state.altitude = snapshot.altitude.clone();
            state.speed = snapshot.speed.clone();
            state.course = snapshot.course.clone();
            state.date = snapshot.date.clone();
            state.latitude = snapshot.latitude.clone();
            state.longitude = snapshot.longitude.clone();
            if !state.hold_raw {
                state.raw_line = snapshot.raw_line.clone();
            }
            state.overflow_count = snapshot.overflow_count;
            state.sentence_count = snapshot.sentence_count;
            if let Some(err) = snapshot.last_error {
                if matches!(err, RxError::FifoOverflowed) {
                    warn!("gps uart overflow");
                    state.hint.clear();
                    state.hint.push_str("GPS overflow").ok();
                } else {
                    warn!("gps uart err {:?}", err);
                    state.hint.clear();
                    let _ = write!(state.hint, "{:?}", err);
                }
            } else if state.hint.as_str() == "GPS overflow" {
                restore_view_hint(&mut state);
            }
            changed = true;
        }

        while let Some(event) = keyboard.poll_event().expect("keyboard poll failed") {
            changed |= handle_key_event(&mut state, event);
        }

        if Instant::now().saturating_duration_since(last_battery_read)
            >= Duration::from_millis(BATTERY_READ_INTERVAL_MS)
        {
            let adc_mv = adc1.read_blocking(&mut battery_pin);
            state.battery_percent =
                battery_level_percent_from_mv(battery_voltage_mv_from_adc_mv(adc_mv));
            last_battery_read = Instant::now();
            changed = true;
        }

        if changed {
            ui_dirty = true;
        }

        if ui_dirty
            && Instant::now().saturating_duration_since(last_draw)
                >= Duration::from_millis(REDRAW_INTERVAL_MS)
        {
            state.frame_count = state.frame_count.wrapping_add(1);
            draw_screen(&mut display, &state)
                .await
                .expect("failed to redraw GPS screen");
            ui_dirty = false;
            last_draw = Instant::now();
        }

        Timer::after(Duration::from_millis(10)).await;
    }
}

fn handle_key_event(state: &mut DemoState, event: cardputer_rs::keyboard::KeyEvent) -> bool {
    if !event.pressed {
        return false;
    }

    match event.key {
        Key::Special(SpecialKey::Up) | Key::Special(SpecialKey::Left) => {
            state.view = previous_view(state.view);
            restore_view_hint(state);
            true
        }
        Key::Special(SpecialKey::Down) | Key::Special(SpecialKey::Right) => {
            state.view = next_view(state.view);
            restore_view_hint(state);
            true
        }
        Key::Char(';') | Key::Char(',') | Key::Char(':') | Key::Char('<') => {
            state.view = previous_view(state.view);
            restore_view_hint(state);
            true
        }
        Key::Char('.') | Key::Char('/') | Key::Char('>') | Key::Char('?') => {
            state.view = next_view(state.view);
            restore_view_hint(state);
            true
        }
        Key::Special(SpecialKey::Enter) => {
            state.hold_raw = !state.hold_raw;
            state.hint.clear();
            if state.hold_raw {
                state.hint.push_str("Raw locked").ok();
            } else {
                state.hint.push_str("Raw live").ok();
            }
            true
        }
        Key::Special(SpecialKey::Esc) => {
            state.view = ViewMode::Overview;
            state.hold_raw = false;
            restore_view_hint(state);
            true
        }
        _ => false,
    }
}

fn previous_view(view: ViewMode) -> ViewMode {
    match view {
        ViewMode::Overview => ViewMode::Raw,
        ViewMode::Info => ViewMode::Overview,
        ViewMode::Raw => ViewMode::Info,
    }
}

fn next_view(view: ViewMode) -> ViewMode {
    match view {
        ViewMode::Overview => ViewMode::Info,
        ViewMode::Info => ViewMode::Raw,
        ViewMode::Raw => ViewMode::Overview,
    }
}

async fn draw_screen<D>(display: &mut D, state: &DemoState) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let pixels = unsafe { &mut *core::ptr::addr_of_mut!(SCREEN_FB) };
    let mut canvas = FrameBuffer::new(pixels, SCREEN_W_USIZE, SCREEN_H_USIZE);
    let title_style = MonoTextStyle::new(&FONT_10X20, Rgb565::WHITE);
    let label_style = MonoTextStyleBuilder::new()
        .font(&FONT_6X10)
        .text_color(Rgb565::new(18, 45, 30))
        .build();
    let value_style = MonoTextStyleBuilder::new()
        .font(&FONT_8X13)
        .text_color(Rgb565::new(31, 62, 31))
        .build();
    let compact_value_style = MonoTextStyleBuilder::new()
        .font(&FONT_6X10)
        .text_color(Rgb565::new(28, 58, 30))
        .build();
    let footer_style = MonoTextStyleBuilder::new()
        .font(&FONT_6X10)
        .text_color(Rgb565::new(20, 36, 31))
        .build();

    let bg = Rgb565::new(1, 4, 6);
    let accent = Rgb565::new(0, 52, 31);
    let warn = Rgb565::new(31, 42, 0);

    let _ = canvas.clear(bg);

    Rectangle::new(Point::new(0, 0), Size::new(SCREEN_W as u32, 24))
        .into_styled(PrimitiveStyle::with_fill(Rgb565::new(2, 17, 19)))
        .draw(&mut canvas)
        .ok();
    Rectangle::new(
        Point::new(0, 24),
        Size::new(SCREEN_W as u32, (SCREEN_H - 24) as u32),
    )
    .into_styled(PrimitiveStyle::with_fill(bg))
    .draw(&mut canvas)
    .ok();

    Text::new("GPS VIEW", Point::new(12, 18), title_style)
        .draw(&mut canvas)
        .ok();
    let local_time = utc_plus_8::<9>(state.utc_time.as_str());
    Text::new(local_time.as_str(), Point::new(128, 17), value_style)
        .draw(&mut canvas)
        .ok();

    match state.view {
        ViewMode::Overview => {
            let _ = draw_overview(&mut canvas, state, label_style, value_style, footer_style);
        }
        ViewMode::Raw => {
            let _ = draw_raw_view(
                &mut canvas,
                state,
                label_style,
                value_style,
                compact_value_style,
                footer_style,
            );
        }
        ViewMode::Info => {
            let _ = draw_info_view(&mut canvas, state, label_style, value_style, footer_style);
        }
    }

    let marker_color = if state.status.starts_with("FIX") {
        accent
    } else {
        warn
    };
    Rectangle::new(Point::new(221, 8), Size::new(11, 11))
        .into_styled(
            PrimitiveStyleBuilder::new()
                .fill_color(marker_color)
                .build(),
        )
        .draw(&mut canvas)
        .ok();
    draw_battery_gauge(&mut canvas, state.battery_percent, 193, 8).ok();

    flush_display_chunked(display, canvas.pixels).await
}

async fn flush_display_chunked<D>(display: &mut D, pixels: &[Rgb565]) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let mut y = 0usize;
    while y < SCREEN_H_USIZE {
        let chunk_rows = core::cmp::min(DISPLAY_CHUNK_ROWS, SCREEN_H_USIZE - y);
        let start = y * SCREEN_W_USIZE;
        let end = start + chunk_rows * SCREEN_W_USIZE;
        display.fill_contiguous(
            &Rectangle::new(
                Point::new(0, y as i32),
                Size::new(SCREEN_W_USIZE as u32, chunk_rows as u32),
            ),
            pixels[start..end].iter().copied(),
        )?;
        y += chunk_rows;
        Timer::after(Duration::from_millis(0)).await;
    }

    Ok(())
}

fn draw_overview<D>(
    display: &mut D,
    state: &DemoState,
    label_style: MonoTextStyle<'_, Rgb565>,
    value_style: MonoTextStyle<'_, Rgb565>,
    footer_style: MonoTextStyle<'_, Rgb565>,
) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let panel_fill = Rgb565::new(2, 10, 13);
    let panel_stroke = Rgb565::new(8, 25, 20);

    draw_card(display, 8, 26, 86, 38, panel_fill, panel_stroke)?;
    draw_card(display, 98, 26, 134, 38, panel_fill, panel_stroke)?;
    draw_card(display, 8, 68, 86, 38, panel_fill, panel_stroke)?;
    draw_card(display, 98, 68, 134, 38, panel_fill, panel_stroke)?;

    draw_label_value(
        display,
        "STATUS",
        fit_text::<9>(state.status.as_str()).as_str(),
        16,
        40,
        label_style,
        value_style,
    )?;
    draw_label_value(
        display,
        "SATS",
        fit_text::<6>(state.satellites.as_str()).as_str(),
        16,
        82,
        label_style,
        value_style,
    )?;
    draw_label_value(
        display,
        "LAT",
        fit_text::<15>(state.latitude.as_str()).as_str(),
        106,
        40,
        label_style,
        value_style,
    )?;
    draw_label_value(
        display,
        "LON",
        fit_text::<15>(state.longitude.as_str()).as_str(),
        106,
        82,
        label_style,
        value_style,
    )?;

    let mut footer = String::<48>::new();
    let _ = write!(footer, "RX {}  {}", state.sentence_count, state.hint);
    let footer_fit = fit_text::<38>(footer.as_str());
    Text::new(footer_fit.as_str(), Point::new(10, 124), footer_style).draw(display)?;
    Ok(())
}

fn draw_raw_view<D>(
    display: &mut D,
    state: &DemoState,
    label_style: MonoTextStyle<'_, Rgb565>,
    value_style: MonoTextStyle<'_, Rgb565>,
    compact_value_style: MonoTextStyle<'_, Rgb565>,
    footer_style: MonoTextStyle<'_, Rgb565>,
) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let panel_fill = Rgb565::new(2, 10, 13);
    let panel_stroke = Rgb565::new(8, 25, 20);

    draw_card(display, 8, 28, 224, 62, panel_fill, panel_stroke)?;
    draw_card(display, 8, 96, 108, 30, panel_fill, panel_stroke)?;
    draw_card(display, 124, 96, 108, 30, panel_fill, panel_stroke)?;

    Text::new("RAW", Point::new(16, 42), label_style).draw(display)?;
    let (raw_a, raw_tail) = split_ascii_line(state.raw_line.as_str(), 35);
    let (raw_b, raw_c) = split_ascii_line(raw_tail, 35);
    Text::new(raw_a, Point::new(16, 56), compact_value_style).draw(display)?;
    Text::new(raw_b, Point::new(16, 68), compact_value_style).draw(display)?;
    Text::new(raw_c, Point::new(16, 80), compact_value_style).draw(display)?;

    draw_label_value(
        display,
        "UTC",
        fit_text::<10>(state.utc_time.as_str()).as_str(),
        16,
        104,
        label_style,
        value_style,
    )?;
    draw_label_value_wrapped(
        display,
        "MODE",
        state.hint.as_str(),
        132,
        106,
        14,
        label_style,
        compact_value_style,
        footer_style,
    )?;
    Ok(())
}

fn draw_info_view<D>(
    display: &mut D,
    state: &DemoState,
    label_style: MonoTextStyle<'_, Rgb565>,
    value_style: MonoTextStyle<'_, Rgb565>,
    footer_style: MonoTextStyle<'_, Rgb565>,
) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let panel_fill = Rgb565::new(2, 10, 13);
    let panel_stroke = Rgb565::new(8, 25, 20);

    draw_card(display, 8, 26, 108, 38, panel_fill, panel_stroke)?;
    draw_card(display, 124, 26, 108, 38, panel_fill, panel_stroke)?;
    draw_card(display, 8, 68, 108, 38, panel_fill, panel_stroke)?;
    draw_card(display, 124, 68, 108, 38, panel_fill, panel_stroke)?;

    draw_label_value(
        display,
        "ALT",
        fit_text::<12>(state.altitude.as_str()).as_str(),
        16,
        40,
        label_style,
        value_style,
    )?;
    draw_label_value(
        display,
        "SPD",
        fit_text::<12>(state.speed.as_str()).as_str(),
        132,
        40,
        label_style,
        value_style,
    )?;
    draw_label_value(
        display,
        "CRS",
        fit_text::<12>(state.course.as_str()).as_str(),
        16,
        82,
        label_style,
        value_style,
    )?;
    draw_label_value(
        display,
        "DATE",
        fit_text::<12>(state.date.as_str()).as_str(),
        132,
        82,
        label_style,
        value_style,
    )?;

    let mut footer = String::<48>::new();
    let _ = write!(footer, "RX {}  {}", state.sentence_count, state.hint);
    let footer_fit = fit_text::<38>(footer.as_str());
    Text::new(footer_fit.as_str(), Point::new(10, 124), footer_style).draw(display)?;
    Ok(())
}

fn draw_card<D>(
    display: &mut D,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    fill: Rgb565,
    stroke: Rgb565,
) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    Rectangle::new(Point::new(x, y), Size::new(w, h))
        .into_styled(
            PrimitiveStyleBuilder::new()
                .fill_color(fill)
                .stroke_color(stroke)
                .stroke_width(1)
                .build(),
        )
        .draw(display)
}

fn draw_label_value<D>(
    display: &mut D,
    label: &str,
    value: &str,
    x: i32,
    y: i32,
    label_style: MonoTextStyle<'_, Rgb565>,
    value_style: MonoTextStyle<'_, Rgb565>,
) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    Text::new(label, Point::new(x, y), label_style).draw(display)?;
    Text::new(value, Point::new(x, y + 18), value_style).draw(display)?;
    Ok(())
}

fn draw_label_value_wrapped<D>(
    display: &mut D,
    label: &str,
    value: &str,
    x: i32,
    y: i32,
    split_at: usize,
    label_style: MonoTextStyle<'_, Rgb565>,
    value_style: MonoTextStyle<'_, Rgb565>,
    value_style_2: MonoTextStyle<'_, Rgb565>,
) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let fitted = fit_text::<31>(value);
    let (line_a, line_b) = split_ascii_line(fitted.as_str(), split_at);
    Text::new(label, Point::new(x, y), label_style).draw(display)?;
    Text::new(line_a, Point::new(x, y + 14), value_style).draw(display)?;
    if !line_b.is_empty() {
        Text::new(line_b, Point::new(x, y + 26), value_style_2).draw(display)?;
    }
    Ok(())
}

fn draw_battery_gauge<D>(display: &mut D, percent: u8, x: i32, y: i32) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let low = percent < 10;
    let stroke = if low {
        Rgb565::new(31, 12, 0)
    } else {
        Rgb565::new(10, 30, 24)
    };
    let active = if low {
        Rgb565::new(31, 16, 0)
    } else {
        Rgb565::new(16, 54, 24)
    };
    let dim = Rgb565::new(3, 14, 12);
    let blocks = match percent {
        75..=100 => 4,
        50..=74 => 3,
        25..=49 => 2,
        10..=24 => 1,
        _ => 0,
    };

    Rectangle::new(Point::new(x, y), Size::new(22, 10))
        .into_styled(PrimitiveStyle::with_stroke(stroke, 1))
        .draw(display)?;
    Rectangle::new(Point::new(x + 22, y + 3), Size::new(2, 4))
        .into_styled(PrimitiveStyle::with_fill(stroke))
        .draw(display)?;

    for idx in 0..4 {
        let fill = if idx < blocks { active } else { dim };
        Rectangle::new(Point::new(x + 2 + (idx as i32 * 5), y + 2), Size::new(4, 6))
            .into_styled(PrimitiveStyle::with_fill(fill))
            .draw(display)?;
    }
    Ok(())
}

fn split_ascii_line(value: &str, split_at: usize) -> (&str, &str) {
    if value.len() <= split_at {
        return (value, "");
    }

    (&value[..split_at], &value[split_at..])
}

fn fit_text<const N: usize>(value: &str) -> String<N> {
    let mut out = String::<N>::new();
    for ch in value.chars() {
        if out.len() == out.capacity() {
            break;
        }
        out.push(ch).ok();
    }
    out
}

fn utc_plus_8<const N: usize>(utc: &str) -> String<N> {
    let mut out = String::<N>::new();
    let Some(hour) = parse_two_digits(utc.get(0..2).unwrap_or_default()) else {
        push_fit(&mut out, utc);
        return out;
    };
    let local_hour = (hour + 8) % 24;
    let _ = write!(out, "{:02}", local_hour);
    if utc.len() > 2 {
        push_fit(&mut out, &utc[2..]);
    }
    out
}

fn parse_two_digits(value: &str) -> Option<u8> {
    if value.len() != 2 {
        return None;
    }
    let bytes = value.as_bytes();
    if !bytes[0].is_ascii_digit() || !bytes[1].is_ascii_digit() {
        return None;
    }
    Some((bytes[0] - b'0') * 10 + (bytes[1] - b'0'))
}

fn push_fit<const N: usize>(target: &mut String<N>, value: &str) {
    for ch in value.chars() {
        if target.len() == target.capacity() {
            break;
        }
        target.push(ch).ok();
    }
}

fn restore_view_hint(state: &mut DemoState) {
    state.hint.clear();
    match (state.view, state.hold_raw) {
        (ViewMode::Overview, _) => {
            state.hint.push_str("Overview").ok();
        }
        (ViewMode::Info, _) => {
            state.hint.push_str("Info").ok();
        }
        (ViewMode::Raw, true) => {
            state.hint.push_str("Raw locked").ok();
        }
        (ViewMode::Raw, false) => {
            state.hint.push_str("Raw sentence").ok();
        }
    }
}
