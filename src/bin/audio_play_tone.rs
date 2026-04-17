#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

use cardputer_rs::{
    audio::Es8311,
    board::{Board, pins},
    display::build_cardputer_display,
    init_logging,
    keyboard::{Key, SpecialKey, Tca8418Keyboard},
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
    dma_buffers,
    i2s::master::{Channels, Config as I2sConfig, DataFormat, I2s},
    time::Rate,
};
use heapless::String;
use log::info;
use micromath::F32Ext;

const SAMPLE_RATE_HZ: u32 = 48_000;
const TONE_HZ: f32 = 440.0;
const TONE_MS: u32 = 80;
const TONE_FRAMES: usize = (SAMPLE_RATE_HZ as usize * TONE_MS as usize) / 1000;
const TONE_BYTES: usize = TONE_FRAMES * 4;

esp_bootloader_esp_idf::esp_app_desc!();

#[derive(Clone, Copy, PartialEq, Eq)]
enum UiMode {
    Idle,
    Playing,
}

struct UiState {
    mode: UiMode,
    play_count: u32,
}

impl UiState {
    fn new() -> Self {
        Self {
            mode: UiMode::Idle,
            play_count: 0,
        }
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
        audio,
        ..
    } = Board::init();
    let cardputer_rs::board::DisplayParts {
        backlight: _backlight,
        rst,
        dc,
        cs,
        spi: lcd_spi,
    } = display;
    let cardputer_rs::board::AudioParts {
        i2s1,
        dma_ch0,
        bclk,
        ws,
        to_codec,
        ..
    } = audio;

    let mut display_buf = [0u8; 512];
    let mut display = build_cardputer_display(lcd_spi, dc, cs, rst, &mut display_buf, &mut delay)
        .expect("failed to init shared Cardputer display");

    let mut codec = Es8311::new(i2c);
    codec
        .init_speaker_path()
        .expect("failed to init ES8311 speaker path");
    codec
        .set_output_volume(80)
        .expect("failed to set ES8311 output volume");
    let i2c = codec.release();

    let mut keyboard = Tca8418Keyboard::new(i2c);
    keyboard.init().expect("failed to init TCA8418 keyboard");
    while keyboard
        .poll_event()
        .expect("failed to drain keyboard startup events")
        .is_some()
    {}

    let (_, _, tx_buffer, tx_descriptors) = dma_buffers!(0, TONE_BYTES);
    let i2s = I2s::new(
        i2s1,
        dma_ch0,
        I2sConfig::new_tdm_philips()
            .with_sample_rate(Rate::from_hz(SAMPLE_RATE_HZ))
            .with_data_format(DataFormat::Data16Channel16)
            .with_channels(Channels::STEREO),
    )
    .expect("failed to create I2S0");

    let mut i2s_tx = i2s
        .i2s_tx
        .with_bclk(bclk)
        .with_ws(ws)
        .with_dout(to_codec)
        .build(tx_descriptors);

    info!(
        "audio play tone ready, i2s(bclk={} ws={} dout={}) tone={}Hz duration={}ms",
        pins::AUDIO_BCLK,
        pins::AUDIO_LRCK,
        pins::AUDIO_TO_CODEC,
        TONE_HZ as u32,
        TONE_MS
    );

    let mut ui = UiState::new();
    draw_ui(&mut display, &ui).expect("failed to draw audio play UI");
    let mut phase = 0usize;

    loop {
        while let Some(event) = keyboard.poll_event().expect("keyboard poll failed") {
            if !event.pressed || event.key != Key::Special(SpecialKey::Enter) {
                continue;
            }

            ui.mode = UiMode::Playing;
            ui.play_count = ui.play_count.saturating_add(1);
            fill_tone_stereo(tx_buffer, &mut phase);
            draw_ui(&mut display, &ui).expect("failed to update audio play UI");
            info!(
                "starting continuous tone playback, session={}",
                ui.play_count
            );

            let mut transfer = i2s_tx
                .write_dma_circular(tx_buffer)
                .expect("failed to start speaker circular DMA");

            let stop_requested = loop {
                let mut stop = false;
                while let Some(event) = keyboard.poll_event().expect("keyboard poll failed") {
                    if event.pressed && event.key == Key::Special(SpecialKey::Enter) {
                        stop = true;
                        break;
                    }
                }

                if stop {
                    break true;
                }

                if transfer
                    .available()
                    .expect("failed to query speaker DMA availability")
                    > 0
                {
                    let _ = transfer
                        .push_with(|buffer| fill_tone_stereo(buffer, &mut phase))
                        .expect("failed to push speaker DMA data");
                }

                Timer::after(Duration::from_millis(1)).await;
            };

            if stop_requested {
                transfer.stop().expect("failed to stop speaker DMA");
                ui.mode = UiMode::Idle;
                draw_ui(&mut display, &ui).expect("failed to redraw idle UI");
                info!(
                    "continuous tone playback stopped, session={}",
                    ui.play_count
                );
            }
        }

        Timer::after(Duration::from_millis(20)).await;
    }
}

fn fill_tone_stereo(buffer: &mut [u8], phase: &mut usize) -> usize {
    let amplitude = 16_000.0f32;
    let phase_step = (2.0 * core::f32::consts::PI * TONE_HZ) / SAMPLE_RATE_HZ as f32;
    let frame_count = buffer.len() / 4;
    for frame in buffer.chunks_exact_mut(4) {
        let angle = *phase as f32 * phase_step;
        let sample = (angle.sin() * amplitude) as i16;
        let bytes = sample.to_le_bytes();
        frame[0] = bytes[0];
        frame[1] = bytes[1];
        frame[2] = bytes[0];
        frame[3] = bytes[1];
        *phase = phase.wrapping_add(1);
    }
    frame_count * 4
}

fn draw_ui<D>(display: &mut D, ui: &UiState) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let title_style = MonoTextStyle::new(&FONT_10X20, Rgb565::WHITE);
    let body_style = MonoTextStyle::new(&FONT_6X10, Rgb565::WHITE);
    let accent_style = MonoTextStyle::new(&FONT_6X10, Rgb565::CYAN);

    display.clear(Rgb565::BLACK)?;

    Rectangle::new(Point::new(8, 8), Size::new(224, 119))
        .into_styled(
            PrimitiveStyleBuilder::new()
                .stroke_color(Rgb565::new(12, 40, 30))
                .stroke_width(2)
                .fill_color(Rgb565::new(1, 6, 8))
                .build(),
        )
        .draw(display)?;

    Line::new(Point::new(18, 58), Point::new(220, 58))
        .into_styled(PrimitiveStyle::with_stroke(Rgb565::MAGENTA, 1))
        .draw(display)?;

    Text::new("Audio Play", Point::new(24, 30), title_style).draw(display)?;
    Text::new("Enter starts, Enter stops", Point::new(24, 48), body_style).draw(display)?;

    let status = match ui.mode {
        UiMode::Idle => "Idle",
        UiMode::Playing => "Streaming",
    };
    let mut line = String::<48>::new();
    let _ = core::fmt::write(
        &mut line,
        format_args!("status={} played={}", status, ui.play_count),
    );
    Text::new(&line, Point::new(24, 78), accent_style).draw(display)?;
    Text::new(
        "440Hz sine wave via circular DMA",
        Point::new(24, 98),
        body_style,
    )
    .draw(display)?;

    Ok(())
}
