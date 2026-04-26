#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

use core::fmt::Write;

use cardputer_rs::{
    audio::Es8311,
    board::Board,
    display::build_cardputer_display,
    init_logging,
    keyboard::{Key, SpecialKey, Tca8418Keyboard},
    recording::WaveformState,
    recording_decode::decode_pcm16_stereo_average,
};
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_6X10, ascii::FONT_10X20},
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{Line, PrimitiveStyle, PrimitiveStyleBuilder, Rectangle},
    text::Text,
};
use esp_backtrace as _;
use esp_hal::{
    Blocking, dma_buffers,
    i2s::master::{Channels, Config as I2sConfig, DataFormat, I2s, I2sRx, I2sTx},
    peripherals,
    time::Rate,
};
use heapless::String;
use log::info;

const RECORD_SAMPLE_RATE_HZ: u32 = 16_000;
const PLAYBACK_SAMPLE_RATE_HZ: u32 = 48_000;
const MAX_RECORD_SECONDS: u32 = 5;
const MAX_RECORD_SAMPLES: usize = (RECORD_SAMPLE_RATE_HZ as usize) * (MAX_RECORD_SECONDS as usize);
const DMA_RX_BYTES: usize = 4 * 4092;
const DMA_TX_BYTES: usize = 4 * 4092;
const UI_REFRESH_MS: u64 = 50;
const PLAYBACK_VOLUME_PERCENT: u8 = 80;
const MICROPHONE_GAIN_DB: u8 = 24;
const WAVEFORM_WIDTH: usize = 200;
const WAVEFORM_TOP: i32 = 64;
const WAVEFORM_HEIGHT: i32 = 22;

static mut RECORDING_PCM: [i16; MAX_RECORD_SAMPLES] = [0; MAX_RECORD_SAMPLES];

esp_bootloader_esp_idf::esp_app_desc!();

#[derive(Clone, Copy, PartialEq, Eq)]
enum UiMode {
    Idle,
    Recording,
    Ready,
    Playing,
}

struct UiState {
    mode: UiMode,
    meter: WaveformState<WAVEFORM_WIDTH>,
    message: String<48>,
    samples_ready: usize,
}

impl UiState {
    fn new() -> Self {
        let mut ui = Self {
            mode: UiMode::Idle,
            meter: WaveformState::new(),
            message: String::new(),
            samples_ready: 0,
        };
        let _ = ui.message.push_str("Enter rec/stop  Tab play");
        ui
    }

    fn start_recording(&mut self) {
        self.mode = UiMode::Recording;
        self.meter.reset();
        self.message.clear();
        let _ = self.message.push_str("Recording... Enter stops");
    }

    fn set_ready(&mut self, samples_ready: usize) {
        self.mode = UiMode::Ready;
        self.samples_ready = samples_ready;
        self.message.clear();
        let _ = ui_message_idle(&mut self.message, self.samples_ready);
    }

    fn start_playing(&mut self) {
        self.mode = UiMode::Playing;
        self.message.clear();
        let _ = self.message.push_str("Playing from RAM...");
    }
}

fn ui_message_idle(buf: &mut String<48>, samples_ready: usize) -> core::fmt::Result {
    if samples_ready == 0 {
        write!(buf, "Enter rec  Tab disabled")
    } else {
        let secs = samples_ready as u32 / RECORD_SAMPLE_RATE_HZ;
        let tenths = ((samples_ready as u32 % RECORD_SAMPLE_RATE_HZ) * 10) / RECORD_SAMPLE_RATE_HZ;
        write!(buf, "Enter rec  Tab play {}.{}s", secs, tenths)
    }
}

#[allow(
    clippy::large_stack_frames,
    reason = "main is a common place to stage board bring-up state."
)]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    init_logging();
    let _spawner = spawner;

    let Board {
        mut delay,
        display,
        i2c,
        ..
    } = Board::init();
    let cardputer_rs::board::DisplayParts {
        backlight: _backlight,
        rst,
        dc,
        cs,
        spi: lcd_spi,
    } = display;
    let mut display_buf = [0u8; 512];
    let mut display = build_cardputer_display(lcd_spi, dc, cs, rst, &mut display_buf, &mut delay)
        .expect("failed to init shared Cardputer display");

    let mut codec = Es8311::new(i2c);
    codec
        .init_microphone_path()
        .expect("failed to init ES8311 microphone path");
    codec
        .set_microphone_pga_max()
        .expect("failed to set ES8311 microphone PGA");
    codec
        .set_microphone_gain_db(MICROPHONE_GAIN_DB)
        .expect("failed to set ES8311 microphone gain");
    let i2c = codec.release();

    let mut keyboard = Tca8418Keyboard::new_and_init(i2c).expect("failed to init TCA8418 keyboard");

    let recording = unsafe { &mut *core::ptr::addr_of_mut!(RECORDING_PCM) };
    let mut raw = [0u8; DMA_RX_BYTES];
    let mut pcm = [0i16; DMA_RX_BYTES / 4];
    let mut ui = UiState::new();

    draw_static_ui(&mut display).expect("failed to draw static UI");
    draw_dynamic_ui(&mut display, &ui).expect("failed to draw dynamic UI");

    info!(
        "audio rec+play RAM ready, rec={}Hz play={}Hz max={}s",
        RECORD_SAMPLE_RATE_HZ, PLAYBACK_SAMPLE_RATE_HZ, MAX_RECORD_SECONDS
    );

    loop {
        while let Some(event) = keyboard.poll_event().expect("keyboard poll failed") {
            if !event.pressed {
                continue;
            }

            match event.key {
                Key::Special(SpecialKey::Enter) if ui.mode != UiMode::Playing => {
                    let samples = record_once(
                        &mut keyboard,
                        &mut raw,
                        &mut pcm,
                        recording,
                        &mut ui,
                        &mut display,
                    )
                    .await;
                    ui.set_ready(samples);
                    draw_dynamic_ui(&mut display, &ui).expect("failed to draw ready UI");
                    info!("audio rec+play captured {} samples", samples);
                }
                Key::Special(SpecialKey::Tab)
                    if ui.samples_ready > 0 && ui.mode != UiMode::Recording =>
                {
                    ui.start_playing();
                    draw_dynamic_ui(&mut display, &ui).expect("failed to draw playing UI");

                    let i2c = keyboard.release();
                    let mut codec = Es8311::new(i2c);
                    codec
                        .init_speaker_path()
                        .expect("failed to init ES8311 speaker path");
                    codec
                        .set_output_volume(PLAYBACK_VOLUME_PERCENT)
                        .expect("failed to set speaker volume");

                    play_from_ram(&recording[..ui.samples_ready]);

                    codec
                        .init_microphone_path()
                        .expect("failed to restore ES8311 microphone path");
                    codec
                        .set_microphone_pga_max()
                        .expect("failed to restore ES8311 microphone PGA");
                    codec
                        .set_microphone_gain_db(MICROPHONE_GAIN_DB)
                        .expect("failed to restore ES8311 microphone gain");
                    let i2c = codec.release();
                    keyboard = Tca8418Keyboard::new_and_init(i2c)
                        .expect("failed to reinit keyboard after playback");

                    ui.set_ready(ui.samples_ready);
                    draw_dynamic_ui(&mut display, &ui).expect("failed to redraw ready UI");
                    info!("audio rec+play playback finished");
                }
                _ => {}
            }
        }

        Timer::after(Duration::from_millis(20)).await;
    }
}

async fn record_once<D>(
    keyboard: &mut Tca8418Keyboard<cardputer_rs::board::BoardI2c>,
    raw: &mut [u8; DMA_RX_BYTES],
    pcm: &mut [i16; DMA_RX_BYTES / 4],
    recording: &mut [i16; MAX_RECORD_SAMPLES],
    ui: &mut UiState,
    display: &mut D,
) -> usize
where
    D: DrawTarget<Color = Rgb565>,
    D::Error: core::fmt::Debug,
{
    ui.start_recording();
    draw_dynamic_ui(display, ui).expect("failed to draw recording UI");

    let (rx_buffer, rx_descriptors, _, _) = dma_buffers!(DMA_RX_BYTES, 0);
    let mut i2s_rx = build_record_i2s(rx_descriptors);

    while keyboard
        .poll_event()
        .expect("failed to drain start key events")
        .is_some()
    {}

    let mut transfer = i2s_rx
        .read_dma_circular(rx_buffer)
        .expect("failed to start circular I2S RX DMA");

    let available = transfer.available().unwrap_or(0);
    if available > 0 {
        let to_drop = available.min(raw.len());
        let _ = transfer
            .pop(&mut raw[..to_drop])
            .expect("failed to flush pre-roll I2S samples");
    }

    loop {
        let mut stop_requested = false;
        while let Some(event) = keyboard.poll_event().expect("keyboard poll failed") {
            if event.pressed && event.key == Key::Special(SpecialKey::Enter) {
                stop_requested = true;
                break;
            }
        }

        let available = transfer.available().unwrap_or(0);
        if available > 0 {
            let popped = transfer
                .pop(&mut raw[..available])
                .expect("failed to pop I2S samples");
            let sample_count = decode_pcm16_stereo_average(&raw[..popped], pcm);
            let remaining = MAX_RECORD_SAMPLES.saturating_sub(ui.meter.samples_recorded as usize);
            let write_count = sample_count.min(remaining);
            if write_count > 0 {
                let start = ui.meter.samples_recorded as usize;
                let end = start + write_count;
                recording[start..end].copy_from_slice(&pcm[..write_count]);
                ui.meter.push_samples(&pcm[..write_count]);
                draw_dynamic_ui(display, ui).expect("failed to update recording UI");
            }
        }

        if stop_requested || (ui.meter.samples_recorded as usize) >= MAX_RECORD_SAMPLES {
            break;
        }

        Timer::after(Duration::from_millis(UI_REFRESH_MS)).await;
    }

    drop(transfer);
    drop(i2s_rx);
    ui.meter.samples_recorded as usize
}

fn build_record_i2s(
    rx_descriptors: &'static mut [esp_hal::dma::DmaDescriptor; 4],
) -> I2sRx<'static, Blocking> {
    let rx_i2s = I2s::new(
        unsafe { peripherals::I2S0::steal() },
        unsafe { peripherals::DMA_CH0::steal() },
        I2sConfig::new_tdm_philips()
            .with_sample_rate(Rate::from_hz(RECORD_SAMPLE_RATE_HZ))
            .with_data_format(DataFormat::Data16Channel16)
            .with_channels(Channels::STEREO),
    )
    .expect("failed to create I2S0");

    rx_i2s
        .i2s_rx
        .with_bclk(unsafe { peripherals::GPIO41::steal() })
        .with_ws(unsafe { peripherals::GPIO43::steal() })
        .with_din(unsafe { peripherals::GPIO46::steal() })
        .build(rx_descriptors)
}

fn build_playback_i2s(
    tx_descriptors: &'static mut [esp_hal::dma::DmaDescriptor; 4],
) -> I2sTx<'static, Blocking> {
    let tx_i2s = I2s::new(
        unsafe { peripherals::I2S1::steal() },
        unsafe { peripherals::DMA_CH1::steal() },
        I2sConfig::new_tdm_philips()
            .with_sample_rate(Rate::from_hz(PLAYBACK_SAMPLE_RATE_HZ))
            .with_data_format(DataFormat::Data16Channel16)
            .with_channels(Channels::STEREO),
    )
    .expect("failed to create I2S1");
    let i2s_tx: I2sTx<'_, Blocking> = tx_i2s
        .i2s_tx
        .with_bclk(unsafe { peripherals::GPIO41::steal() })
        .with_ws(unsafe { peripherals::GPIO43::steal() })
        .with_dout(unsafe { peripherals::GPIO42::steal() })
        .build(tx_descriptors);
    i2s_tx
}

fn play_from_ram(samples: &[i16]) {
    let (_, _, tx_buffer, tx_descriptors) = dma_buffers!(0, DMA_TX_BYTES);
    let mut i2s_tx = build_playback_i2s(tx_descriptors);
    let mut sample_idx = 0usize;
    let initial = fill_playback_buffer(samples, &mut sample_idx, tx_buffer);
    if initial == 0 {
        return;
    }

    let mut transfer = i2s_tx
        .write_dma_circular(tx_buffer)
        .expect("failed to start playback DMA");

    loop {
        let available = transfer
            .available()
            .expect("failed to query playback DMA availability");
        if available > 0 {
            let written = transfer
                .push_with(|buffer| fill_playback_buffer(samples, &mut sample_idx, buffer))
                .expect("failed to push playback data");
            if written == 0 {
                break;
            }
        }
        core::hint::spin_loop();
    }

    transfer.stop().expect("failed to stop playback DMA");
}

fn fill_playback_buffer(samples: &[i16], sample_idx: &mut usize, out: &mut [u8]) -> usize {
    let mut out_idx = 0usize;
    while *sample_idx < samples.len() && out_idx + 12 <= out.len() {
        let bytes = samples[*sample_idx].to_le_bytes();
        for rep in 0..3 {
            let frame_idx = out_idx + rep * 4;
            out[frame_idx] = bytes[0];
            out[frame_idx + 1] = bytes[1];
            out[frame_idx + 2] = bytes[0];
            out[frame_idx + 3] = bytes[1];
        }
        out_idx += 12;
        *sample_idx += 1;
    }
    out_idx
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

    Rectangle::new(Point::new(8, 4), Size::new(224, 127))
        .into_styled(frame_style)
        .draw(display)?;

    Rectangle::new(Point::new(14, 12), Size::new(2, 108))
        .into_styled(PrimitiveStyle::with_fill(Rgb565::new(18, 0, 31)))
        .draw(display)?;

    Text::new("Rec Play RAM", Point::new(24, 28), title_style).draw(display)?;
    Line::new(Point::new(18, 58), Point::new(220, 58))
        .into_styled(PrimitiveStyle::with_stroke(Rgb565::new(22, 0, 28), 1))
        .draw(display)?;
    Text::new("Enter rec  Tab replay", Point::new(24, 98), body_style).draw(display)?;

    Ok(())
}

fn draw_dynamic_ui<D>(display: &mut D, ui: &UiState) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let status_style = MonoTextStyle::new(&FONT_6X10, Rgb565::CYAN);
    let body_style = MonoTextStyle::new(&FONT_6X10, Rgb565::WHITE);

    Rectangle::new(Point::new(24, 30), Size::new(180, 10))
        .into_styled(PrimitiveStyle::with_fill(Rgb565::new(1, 6, 8)))
        .draw(display)?;
    Rectangle::new(Point::new(24, 46), Size::new(180, 12))
        .into_styled(PrimitiveStyle::with_fill(Rgb565::new(1, 6, 8)))
        .draw(display)?;
    Rectangle::new(Point::new(24, 102), Size::new(180, 24))
        .into_styled(PrimitiveStyle::with_fill(Rgb565::BLACK))
        .draw(display)?;

    let mode = match ui.mode {
        UiMode::Idle => "idle",
        UiMode::Recording => "rec",
        UiMode::Ready => "ready",
        UiMode::Playing => "play",
    };
    let mut line = String::<48>::new();
    let _ = write!(line, "mode={} ready={}", mode, ui.samples_ready);
    Text::new(&line, Point::new(24, 40), body_style).draw(display)?;
    Text::new(&ui.message, Point::new(24, 56), status_style).draw(display)?;

    let mut footer = String::<64>::new();
    let elapsed = ui.meter.samples_recorded / u64::from(RECORD_SAMPLE_RATE_HZ);
    let _ = write!(
        footer,
        "{} / {} s peak:{}",
        elapsed, MAX_RECORD_SECONDS, ui.meter.peak_abs
    );
    Text::new(&footer, Point::new(24, 112), body_style).draw(display)?;

    if ui.meter.samples_recorded == 0 {
        clear_waveform(display)
    } else {
        draw_waveform(display, ui)
    }
}

fn clear_waveform<D>(display: &mut D) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    Rectangle::new(
        Point::new(20, WAVEFORM_TOP),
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
        Point::new(20, WAVEFORM_TOP + WAVEFORM_HEIGHT / 2),
        Point::new(
            20 + WAVEFORM_WIDTH as i32 - 1,
            WAVEFORM_TOP + WAVEFORM_HEIGHT / 2,
        ),
    )
    .into_styled(PrimitiveStyle::with_stroke(Rgb565::new(10, 22, 14), 1))
    .draw(display)
}

fn draw_waveform<D>(display: &mut D, ui: &UiState) -> Result<(), D::Error>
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

    let scale = ui.meter.peak_abs.max(1024) as i32;
    let stroke = PrimitiveStyle::with_stroke(Rgb565::YELLOW, 1);

    for x in 0..(WAVEFORM_WIDTH - 1) {
        let s1 = ui.meter.waveform[x] as i32;
        let s2 = ui.meter.waveform[x + 1] as i32;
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
