#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

use core::fmt::Write;

use cardputer_rs::{audio::Es8311, board::pins, init_logging};
use display_interface_spi::SPIInterface;
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_10X20, ascii::FONT_6X10},
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{Line, PrimitiveStyle, PrimitiveStyleBuilder, Rectangle},
    text::Text,
};
use embedded_hal_bus::spi::ExclusiveDevice;
use esp_backtrace as _;
use esp_hal::{
    Blocking,
    clock::CpuClock,
    delay::Delay,
    dma_buffers,
    gpio::{Level, Output, OutputConfig},
    i2c::master::{Config as I2cConfig, I2c},
    i2s::master::{Channels, Config as I2sConfig, DataFormat, I2s},
    spi::{
        Mode,
        master::{Config as SpiConfig, Spi},
    },
    time::Rate,
    timer::timg::TimerGroup,
};
use heapless::String;
use log::info;
use mipidsi08::{
    Builder,
    models::ST7789,
    options::{ColorInversion, Orientation, Rotation},
};

const DISPLAY_WIDTH: u16 = 135;
const DISPLAY_HEIGHT: u16 = 240;
const DISPLAY_OFFSET_X: u16 = 52;
const DISPLAY_OFFSET_Y: u16 = 40;
const SAMPLE_RATE_HZ: u32 = 16_000;
const WAVEFORM_WIDTH: usize = 200;
const WAVEFORM_TOP: i32 = 80;
const WAVEFORM_HEIGHT: i32 = 34;
const DMA_RX_BYTES: usize = 4 * 4092;
const UI_REFRESH_MS: u64 = 50;

esp_bootloader_esp_idf::esp_app_desc!();

struct AudioUi {
    waveform: [i16; WAVEFORM_WIDTH],
    newest_sample: i16,
    sample_batches: u32,
    peak_abs: i16,
}

impl AudioUi {
    fn new() -> Self {
        Self {
            waveform: [0; WAVEFORM_WIDTH],
            newest_sample: 0,
            sample_batches: 0,
            peak_abs: 1,
        }
    }

    fn push_samples(&mut self, pcm: &[i16]) {
        for &sample in pcm {
            self.waveform.rotate_left(1);
            self.waveform[WAVEFORM_WIDTH - 1] = sample;
            self.newest_sample = sample;
            self.peak_abs = self.peak_abs.max(sample.saturating_abs());
        }
        self.sample_batches = self.sample_batches.saturating_add(1);
        self.peak_abs = self.peak_abs.saturating_sub((self.peak_abs / 32).max(1));
        self.peak_abs = self.peak_abs.max(1);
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
    esp_rtos::start(timg0.timer0);

    let _spawner = spawner;
    let _backlight = Output::new(
        peripherals.GPIO38,
        Level::High,
        OutputConfig::default(),
    );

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

    let spi_device = ExclusiveDevice::new_no_delay(spi, cs)
        .expect("failed to build exclusive SPI device");
    let di = SPIInterface::new(spi_device, dc);

    let mut delay = Delay::new();
    let mut display = Builder::new(ST7789, di)
        .display_size(DISPLAY_WIDTH, DISPLAY_HEIGHT)
        .display_offset(DISPLAY_OFFSET_X, DISPLAY_OFFSET_Y)
        .orientation(Orientation::new().rotate(Rotation::Deg90))
        .invert_colors(ColorInversion::Inverted)
        .reset_pin(rst)
        .init(&mut delay)
        .expect("failed to init ST7789 via mipidsi 0.8");

    let i2c_config = I2cConfig::default().with_frequency(Rate::from_khz(100));
    let i2c = I2c::new(peripherals.I2C0, i2c_config)
        .expect("failed to create I2C0")
        .with_sda(peripherals.GPIO8)
        .with_scl(peripherals.GPIO9);

    let mut codec = Es8311::new(i2c);
    codec
        .init_microphone_path()
        .expect("failed to init ES8311 microphone path");
    let i2c = codec.release();
    drop(i2c);

    let (mut rx_buffer, rx_descriptors, _, _) = dma_buffers!(DMA_RX_BYTES, 0);
    let i2s = I2s::new(
        peripherals.I2S0,
        peripherals.DMA_CH0,
        I2sConfig::new_tdm_philips()
            .with_sample_rate(Rate::from_hz(SAMPLE_RATE_HZ))
            .with_data_format(DataFormat::Data16Channel16)
            .with_channels(Channels::STEREO),
    )
    .expect("failed to create I2S0");

    let mut i2s_rx = i2s
        .i2s_rx
        .with_bclk(peripherals.GPIO41)
        .with_ws(peripherals.GPIO43)
        .with_din(peripherals.GPIO46)
        .build(rx_descriptors);

    let mut transfer = i2s_rx
        .read_dma_circular(&mut rx_buffer)
        .expect("failed to start circular I2S RX DMA");

    info!(
        "audio record demo ready, i2c(sda={} scl={}) i2s(bclk={} ws={} codec_in={} codec_out={} rx_din={}) rate={}Hz",
        pins::I2C_SDA,
        pins::I2C_SCL,
        pins::AUDIO_BCLK,
        pins::AUDIO_LRCK,
        pins::AUDIO_TO_CODEC,
        pins::AUDIO_FROM_CODEC,
        pins::AUDIO_FROM_CODEC,
        SAMPLE_RATE_HZ
    );

    let mut ui = AudioUi::new();
    let mut raw = [0u8; DMA_RX_BYTES];
    let mut pcm = [0i16; DMA_RX_BYTES / 4];
    let mut last_drawn_batch = 0;

    draw_static_ui(&mut display).expect("failed to draw initial audio UI");
    draw_dynamic_ui(&mut display, &ui).expect("failed to draw dynamic audio UI");

    loop {
        let available = transfer.available().unwrap_or(0);
        if available > 0 {
            let popped = transfer
                .pop(&mut raw[..available])
                .expect("failed to pop I2S samples");

            let sample_count = decode_pcm16_stereo_peak(&raw[..popped], &mut pcm);
            ui.push_samples(&pcm[..sample_count]);
        }

        if ui.sample_batches != last_drawn_batch {
            draw_dynamic_ui(&mut display, &ui).expect("failed to update audio UI");
            last_drawn_batch = ui.sample_batches;
        }

        Timer::after(Duration::from_millis(UI_REFRESH_MS)).await;
    }
}

fn decode_pcm16_stereo_peak(input: &[u8], output: &mut [i16]) -> usize {
    let mut count = 0;

    for frame in input.chunks_exact(4) {
        if count == output.len() {
            break;
        }

        let left = i16::from_le_bytes([frame[0], frame[1]]);
        let right = i16::from_le_bytes([frame[2], frame[3]]);
        output[count] = if left.saturating_abs() >= right.saturating_abs() {
            left
        } else {
            right
        };
        count += 1;
    }

    count
}

fn draw_static_ui<D>(display: &mut D) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let title_style = MonoTextStyle::new(&FONT_10X20, Rgb565::WHITE);
    let body_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(24, 52, 31));

    let frame_style = PrimitiveStyleBuilder::new()
        .stroke_color(Rgb565::new(12, 40, 30))
        .stroke_width(2)
        .fill_color(Rgb565::new(1, 6, 8))
        .build();

    display.clear(Rgb565::BLACK)?;

    Rectangle::new(Point::new(8, 8), Size::new(224, 119))
        .into_styled(frame_style)
        .draw(display)?;

    Rectangle::new(Point::new(12, 16), Size::new(6, 96))
        .into_styled(PrimitiveStyle::with_fill(Rgb565::GREEN))
        .draw(display)?;

    Text::new("Audio Record", Point::new(24, 32), title_style).draw(display)?;
    Text::new("ES8311 + I2S RX DMA", Point::new(24, 48), body_style).draw(display)?;

    Line::new(Point::new(18, 72), Point::new(220, 72))
        .into_styled(PrimitiveStyle::with_stroke(Rgb565::MAGENTA, 1))
        .draw(display)?;

    Text::new("Speak near the mic", Point::new(24, 122), body_style).draw(display)?;

    Ok(())
}

fn draw_dynamic_ui<D>(display: &mut D, ui: &AudioUi) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let status_style = MonoTextStyle::new(&FONT_6X10, Rgb565::CYAN);

    Rectangle::new(Point::new(24, 54), Size::new(180, 12))
        .into_styled(PrimitiveStyle::with_fill(Rgb565::new(1, 6, 8)))
        .draw(display)?;

    let mut line = String::<64>::new();
    let _ = write!(
        line,
        "16k newest:{} peak:{}",
        ui.newest_sample,
        ui.peak_abs
    );
    Text::new(&line, Point::new(24, 62), status_style).draw(display)?;

    draw_waveform(display, ui)
}

fn draw_waveform<D>(display: &mut D, ui: &AudioUi) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let origin_x = 20;
    let origin_y = WAVEFORM_TOP;
    let center_y = origin_y + WAVEFORM_HEIGHT / 2;

    Rectangle::new(
        Point::new(origin_x, origin_y),
        Size::new(WAVEFORM_WIDTH as u32, WAVEFORM_HEIGHT as u32),
    )
    .into_styled(
        PrimitiveStyleBuilder::new()
            .stroke_color(Rgb565::new(8, 16, 10))
            .stroke_width(1)
            .fill_color(Rgb565::BLACK)
            .build(),
    )
    .draw(display)?;

    Line::new(
        Point::new(origin_x, center_y),
        Point::new(origin_x + WAVEFORM_WIDTH as i32 - 1, center_y),
    )
    .into_styled(PrimitiveStyle::with_stroke(Rgb565::new(10, 22, 14), 1))
    .draw(display)?;

    let scale = ui.peak_abs.max(1024) as i32;
    let stroke = PrimitiveStyle::with_stroke(Rgb565::YELLOW, 1);

    for x in 0..(WAVEFORM_WIDTH - 1) {
        let s1 = ui.waveform[x] as i32;
        let s2 = ui.waveform[x + 1] as i32;
        let mut y1 = center_y - (s1 * ((WAVEFORM_HEIGHT / 2) - 2) / scale);
        let mut y2 = center_y - (s2 * ((WAVEFORM_HEIGHT / 2) - 2) / scale);

        y1 = y1.clamp(origin_y + 1, origin_y + WAVEFORM_HEIGHT - 2);
        y2 = y2.clamp(origin_y + 1, origin_y + WAVEFORM_HEIGHT - 2);

        let top = y1.min(y2);
        let bottom = y1.max(y2);

        Line::new(
            Point::new(origin_x + x as i32, top),
            Point::new(origin_x + x as i32, bottom),
        )
        .into_styled(stroke)
        .draw(display)?;
    }

    Ok(())
}
