#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

use core::fmt::Write;

use cardputer_rs::{
    audio::{Es8311, WavFormat, WavParseError, parse_wav_header},
    board::Board,
    display::build_cardputer_display,
    init_logging,
    keyboard::{Key, SpecialKey, Tca8418Keyboard},
    recording::format_bytes_short,
    sdcard::{SdFile, SdSpiDevice, SdVolumeManager, new_volume_manager},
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
use embedded_sdmmc::{Mode as FileMode, RawDirectory, VolumeIdx};
use esp_backtrace as _;
use esp_hal::{
    delay::Delay,
    dma_buffers,
    i2s::master::{Channels, Config as I2sConfig, DataFormat, I2s, UnitConfig},
    time::Rate,
};
use heapless::{String, Vec};
use log::info;

const MAX_WAV_FILES: usize = 64;
const MAX_WAV_SCAN: usize = 128;
const HEADER_BYTES: usize = 4096;
const DMA_TX_BYTES: usize = 4 * 4092;
const MONO_STAGE_BYTES: usize = DMA_TX_BYTES / 2;
const DEFAULT_VOLUME_PERCENT: u8 = 80;
const VOLUME_STEP_PERCENT: u8 = 5;

esp_bootloader_esp_idf::esp_app_desc!();

#[derive(Clone, Copy, PartialEq, Eq)]
enum UiMode {
    Browsing,
    Playing,
}

#[derive(Clone)]
struct WavFileEntry {
    name: String<12>,
    size: u32,
}

struct UiState {
    mode: UiMode,
    selected: usize,
    files: Vec<WavFileEntry, MAX_WAV_FILES>,
    volume_percent: u8,
    title: String<24>,
    info: String<48>,
    footer: String<48>,
    skipped_overflow: usize,
}

impl UiState {
    fn new() -> Self {
        Self {
            mode: UiMode::Browsing,
            selected: 0,
            files: Vec::new(),
            volume_percent: DEFAULT_VOLUME_PERCENT,
            title: String::new(),
            info: String::new(),
            footer: String::new(),
            skipped_overflow: 0,
        }
    }

    fn selected_file(&self) -> Option<&WavFileEntry> {
        self.files.get(self.selected)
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
        sd,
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
    let cardputer_rs::board::SdParts {
        spi: sd_spi,
        cs: sd_cs,
    } = sd;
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
        .set_output_volume(DEFAULT_VOLUME_PERCENT)
        .expect("failed to set ES8311 output volume");
    let i2c = codec.release();

    let mut keyboard = Tca8418Keyboard::new(i2c);
    keyboard.init().expect("failed to init TCA8418 keyboard");
    drain_keyboard(&mut keyboard);

    let sd_device = SdSpiDevice::new(sd_spi, sd_cs, Delay::new())
        .expect("failed to build exclusive SPI device for SD");
    let sdcard = embedded_sdmmc::SdCard::new(sd_device, Delay::new());
    let volume_mgr = new_volume_manager(sdcard);
    let volume = volume_mgr
        .open_volume(VolumeIdx(0))
        .expect("failed to open SD volume 0");
    let raw_volume = volume.to_raw_volume();
    let root_dir = volume_mgr
        .open_root_dir(raw_volume)
        .expect("failed to open SD root directory");

    let (_, _, tx_buffer, tx_descriptors) = dma_buffers!(0, DMA_TX_BYTES);
    let i2s = I2s::new(
        i2s1,
        dma_ch0,
        I2sConfig::new_tdm_philips()
            .with_sample_rate(Rate::from_hz(48_000))
            .with_data_format(DataFormat::Data16Channel16)
            .with_channels(Channels::STEREO),
    )
    .expect("failed to create I2S1");

    let mut i2s_tx = i2s
        .i2s_tx
        .with_bclk(bclk)
        .with_ws(ws)
        .with_dout(to_codec)
        .build(tx_descriptors);

    let mut ui = UiState::new();
    scan_wav_files(&volume_mgr, root_dir, &mut ui);
    let mut header_buf = [0u8; HEADER_BYTES];
    refresh_selection_info(&volume_mgr, root_dir, &mut ui, &mut header_buf);
    draw_ui(&mut display, &ui).expect("failed to draw WAV player UI");

    let mut mono_stage = [0u8; MONO_STAGE_BYTES];

    loop {
        while let Some(event) = keyboard.poll_event().expect("keyboard poll failed") {
            if !event.pressed {
                continue;
            }

            match event.key {
                Key::Special(SpecialKey::Tab) if !ui.files.is_empty() => {
                    ui.selected = (ui.selected + 1) % ui.files.len();
                    refresh_selection_info(&volume_mgr, root_dir, &mut ui, &mut header_buf);
                    draw_ui(&mut display, &ui).expect("failed to redraw WAV player UI");
                }
                Key::Special(SpecialKey::Backspace) if !ui.files.is_empty() => {
                    ui.selected = if ui.selected == 0 {
                        ui.files.len() - 1
                    } else {
                        ui.selected - 1
                    };
                    refresh_selection_info(&volume_mgr, root_dir, &mut ui, &mut header_buf);
                    draw_ui(&mut display, &ui).expect("failed to redraw WAV player UI");
                }
                Key::Special(SpecialKey::Up) | Key::Special(SpecialKey::Right) => {
                    if ui.volume_percent < 100 {
                        ui.volume_percent = (ui.volume_percent + VOLUME_STEP_PERCENT).min(100);
                        info!("player volume set to {}%", ui.volume_percent);
                        keyboard = apply_browsing_volume(keyboard, ui.volume_percent);
                        refresh_selection_info(&volume_mgr, root_dir, &mut ui, &mut header_buf);
                        draw_ui(&mut display, &ui)
                            .expect("failed to redraw WAV player UI after volume increase");
                    }
                }
                Key::Special(SpecialKey::Down) | Key::Special(SpecialKey::Left) => {
                    if ui.volume_percent > 0 {
                        ui.volume_percent =
                            ui.volume_percent.saturating_sub(VOLUME_STEP_PERCENT);
                        info!("player volume set to {}%", ui.volume_percent);
                        keyboard = apply_browsing_volume(keyboard, ui.volume_percent);
                        refresh_selection_info(&volume_mgr, root_dir, &mut ui, &mut header_buf);
                        draw_ui(&mut display, &ui)
                            .expect("failed to redraw WAV player UI after volume decrease");
                    }
                }
                Key::Special(SpecialKey::Enter) => {
                    if let Some(file_entry) = ui.selected_file().cloned() {
                        let header_len = read_wav_prefix(
                            &volume_mgr,
                            root_dir,
                            file_entry.name.as_str(),
                            &mut header_buf,
                        );
                        match parse_wav_header(&header_buf[..header_len]) {
                            Ok(format) => {
                                info!(
                                    "selected WAV: name={} size={} fmt={} ch={} rate={} bits={} data_offset={} data_bytes={}",
                                    file_entry.name.as_str(),
                                    file_entry.size,
                                    format.audio_format,
                                    format.channels,
                                    format.sample_rate_hz,
                                    format.bits_per_sample,
                                    format.data_offset,
                                    format.data_bytes
                                );
                                if is_supported_wav(format) {
                                    let i2c = keyboard.release();
                                    let mut codec = Es8311::new(i2c);
                                    play_selected_wav(
                                        &volume_mgr,
                                        root_dir,
                                        &mut codec,
                                        &mut i2s_tx,
                                        tx_buffer,
                                        file_entry.name.as_str(),
                                        format,
                                        &mut mono_stage,
                                        &mut ui,
                                        &mut display,
                                    );
                                    let i2c = codec.release();
                                    keyboard = Tca8418Keyboard::new(i2c);
                                    keyboard
                                        .init()
                                        .expect("failed to reinit keyboard after playback");
                                    drain_keyboard(&mut keyboard);

                                    refresh_selection_info(
                                        &volume_mgr,
                                        root_dir,
                                        &mut ui,
                                        &mut header_buf,
                                    );
                                    draw_ui(&mut display, &ui)
                                        .expect("failed to redraw WAV player UI");
                                }
                            }
                            Err(err) => {
                                info!(
                                    "selected WAV has invalid header: {} error={:?} probe={}",
                                    file_entry.name.as_str(),
                                    err,
                                    describe_wav_prefix(&header_buf[..header_len])
                                );
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        Timer::after(Duration::from_millis(20)).await;
    }
}

fn play_selected_wav<'a, D>(
    volume_mgr: &'a SdVolumeManager<'a>,
    root_dir: RawDirectory,
    codec: &mut Es8311<cardputer_rs::board::BoardI2c>,
    i2s_tx: &mut esp_hal::i2s::master::I2sTx<'_, esp_hal::Blocking>,
    tx_buffer: &mut [u8; DMA_TX_BYTES],
    file_name: &str,
    format: WavFormat,
    mono_stage: &mut [u8],
    ui: &mut UiState,
    display: &mut D,
) where
    D: DrawTarget<Color = Rgb565>,
    D::Error: core::fmt::Debug,
{
    let file = volume_mgr
        .open_file_in_dir(root_dir, file_name, FileMode::ReadOnly)
        .expect("failed to reopen WAV file")
        .to_file(volume_mgr);
    file.seek_from_start(format.data_offset)
        .expect("failed to seek to WAV data");

    apply_speaker_rate(codec, &format, ui.volume_percent)
        .expect("failed to configure speaker sample rate");
    info!(
        "play WAV start: file={} input_rate={} output_rate={} ch={} bits={}",
        file_name,
        format.sample_rate_hz,
        playback_sample_rate_hz(format.sample_rate_hz),
        format.channels,
        format.bits_per_sample
    );
    i2s_tx
        .apply_config(&speaker_unit_config(format.sample_rate_hz))
        .expect("failed to reconfigure I2S TX");

    ui.mode = UiMode::Playing;
    ui.footer.clear();
    let channels = if format.channels == 1 {
        "mono"
    } else {
        "stereo"
    };
    let _ = write!(
        ui.footer,
        "Play {} {}Hz {}-bit V{}%",
        channels, format.sample_rate_hz, format.bits_per_sample, ui.volume_percent
    );
    draw_ui(display, ui).expect("failed to draw playing WAV UI");

    let initial = fill_tx_buffer(&file, format, tx_buffer, mono_stage);
    info!("play WAV initial fill bytes={}", initial);
    if initial == 0 {
        ui.mode = UiMode::Browsing;
        info!("play WAV aborted: initial fill returned 0 bytes");
        return;
    }

    let mut transfer = i2s_tx
        .write_dma_circular(tx_buffer)
        .expect("failed to start WAV playback DMA");
    let mut chunk_count = 0usize;

    loop {
        let available = transfer
            .available()
            .expect("failed to query WAV playback DMA availability");
        if available > 0 {
            let written = transfer
                .push_with(|buffer| fill_tx_buffer(&file, format, buffer, mono_stage))
                .expect("failed to push WAV playback data");
            chunk_count += 1;
            if chunk_count <= 4 || written == 0 {
                info!(
                    "play WAV chunk={} available={} written={} eof={}",
                    chunk_count,
                    available,
                    written,
                    file.is_eof()
                );
            }
            if written == 0 {
                info!("play WAV reached end of file after {} chunks", chunk_count);
                break;
            }
        }

        core::hint::spin_loop();
    }

    transfer.stop().expect("failed to stop WAV playback DMA");
    info!(
        "play WAV stopped: file={} chunks={}",
        file_name, chunk_count
    );
    ui.mode = UiMode::Browsing;
}

fn drain_keyboard(keyboard: &mut Tca8418Keyboard<cardputer_rs::board::BoardI2c>) {
    while keyboard
        .poll_event()
        .expect("failed to drain keyboard events")
        .is_some()
    {}
}

fn apply_browsing_volume(
    keyboard: Tca8418Keyboard<cardputer_rs::board::BoardI2c>,
    volume_percent: u8,
) -> Tca8418Keyboard<cardputer_rs::board::BoardI2c> {
    let (i2c, modifiers) = keyboard.release_with_modifiers();
    let mut codec = Es8311::new(i2c);
    codec
        .set_output_volume(volume_percent)
        .expect("failed to update ES8311 output volume");
    let i2c = codec.release();
    let mut keyboard = Tca8418Keyboard::new_with_modifiers(i2c, modifiers);
    keyboard
        .init()
        .expect("failed to reinit keyboard after volume change");
    drain_keyboard(&mut keyboard);
    keyboard
}

fn scan_wav_files(volume_mgr: &SdVolumeManager<'_>, root_dir: RawDirectory, ui: &mut UiState) {
    ui.files.clear();
    ui.skipped_overflow = 0;

    let _ = volume_mgr.iterate_dir(root_dir, |entry| {
        if entry.attributes.is_directory() {
            return;
        }

        let mut name = String::<12>::new();
        let _ = write!(name, "{}", entry.name);
        if !is_wav_name(name.as_str()) {
            return;
        }

        if ui
            .files
            .push(WavFileEntry {
                name,
                size: entry.size,
            })
            .is_err()
        {
            ui.skipped_overflow += 1;
        }
    });
}

fn refresh_selection_info(
    volume_mgr: &SdVolumeManager<'_>,
    root_dir: RawDirectory,
    ui: &mut UiState,
    header_buf: &mut [u8; HEADER_BYTES],
) {
    ui.title.clear();
    ui.info.clear();
    ui.footer.clear();

    if ui.files.is_empty() {
        let _ = ui.title.push_str("No WAV files");
        let _ = write!(ui.info, "Copy WAV to SD  V{}%", ui.volume_percent);
        let _ = ui.footer.push_str("Fn+Arrows volume");
        return;
    }

    let file = ui.selected_file().cloned().unwrap();
    let size = format_bytes_short(file.size);
    let _ = write!(
        ui.title,
        "[{}/{}] {}",
        ui.selected + 1,
        ui.files.len(),
        file.name
    );

    match inspect_wav_file(volume_mgr, root_dir, file.name.as_str(), header_buf) {
        Ok(format) if is_supported_wav(format) => {
            let channels = if format.channels == 1 {
                "mono"
            } else {
                "stereo"
            };
            let _ = write!(
                ui.info,
                "{} {} {}b {} V{}%",
                format.sample_rate_hz,
                channels,
                format.bits_per_sample,
                size,
                ui.volume_percent
            );
            if ui.skipped_overflow > 0 {
                let _ = write!(
                    ui.footer,
                    "Fn+Arrows vol  more{}",
                    ui.skipped_overflow
                );
            } else {
                let _ = ui.footer.push_str("Tab/Bksp file  Enter play");
            }
        }
        Ok(format) => {
            let _ = write!(
                ui.info,
                "{} bad {}Hz c{} {}b V{}%",
                size,
                format.sample_rate_hz,
                format.channels,
                format.bits_per_sample,
                ui.volume_percent
            );
            let _ = ui.footer.push_str("Need PCM16 16k/48k");
        }
        Err(_) => {
            let _ = write!(ui.info, "{} bad header V{}%", size, ui.volume_percent);
            let _ = ui.footer.push_str("Fn+Arrows volume");
        }
    }
}

fn inspect_wav_file(
    volume_mgr: &SdVolumeManager<'_>,
    root_dir: RawDirectory,
    name: &str,
    header_buf: &mut [u8; HEADER_BYTES],
) -> Result<WavFormat, WavParseError> {
    let len = read_wav_prefix(volume_mgr, root_dir, name, header_buf);
    parse_wav_header(&header_buf[..len])
}

fn read_wav_prefix(
    volume_mgr: &SdVolumeManager<'_>,
    root_dir: RawDirectory,
    name: &str,
    header_buf: &mut [u8; HEADER_BYTES],
) -> usize {
    let file = volume_mgr
        .open_file_in_dir(root_dir, name, FileMode::ReadOnly)
        .expect("failed to open WAV file for header probe")
        .to_file(volume_mgr);
    file.read(header_buf).unwrap_or(0)
}

fn describe_wav_prefix(bytes: &[u8]) -> String<192> {
    let mut text = String::<192>::new();
    if bytes.len() < 12 {
        let _ = write!(text, "len={} too short", bytes.len());
        return text;
    }

    let riff = core::str::from_utf8(&bytes[0..4]).unwrap_or("????");
    let wave = core::str::from_utf8(&bytes[8..12]).unwrap_or("????");
    let _ = write!(text, "len={} riff={} wave={}", bytes.len(), riff, wave);

    let mut offset = 12usize;
    let mut count = 0usize;
    while offset + 8 <= bytes.len() && count < 6 {
        let id_bytes = &bytes[offset..offset + 4];
        let chunk_id = core::str::from_utf8(id_bytes).unwrap_or("????");
        let chunk_len =
            u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let _ = write!(text, " [{}:{}]", chunk_id, chunk_len);
        offset += 8;
        if offset + chunk_len > bytes.len() {
            let _ = write!(text, " truncated@{}", offset + chunk_len);
            break;
        }
        offset += chunk_len + (chunk_len & 1);
        count += 1;
    }

    text
}

fn apply_speaker_rate(
    codec: &mut Es8311<cardputer_rs::board::BoardI2c>,
    format: &WavFormat,
    volume_percent: u8,
) -> Result<(), <cardputer_rs::board::BoardI2c as embedded_hal::i2c::ErrorType>::Error> {
    let _ = format;
    codec.init_speaker_path()?;
    codec.set_output_volume(volume_percent)
}

fn speaker_unit_config(sample_rate_hz: u32) -> UnitConfig {
    let output_rate_hz = playback_sample_rate_hz(sample_rate_hz);
    UnitConfig::new_tdm_philips()
        .with_sample_rate(Rate::from_hz(output_rate_hz))
        .with_data_format(DataFormat::Data16Channel16)
        .with_channels(Channels::STEREO)
}

fn fill_tx_buffer(
    file: &SdFile<'_>,
    format: WavFormat,
    out: &mut [u8],
    mono_stage: &mut [u8],
) -> usize {
    if format.sample_rate_hz == 48_000 && format.channels == 2 {
        let stereo_len = out.len() & !3;
        file.read(&mut out[..stereo_len]).unwrap_or(0) & !3
    } else if format.sample_rate_hz == 48_000 {
        let max_in = core::cmp::min(out.len() / 2, mono_stage.len()) & !1;
        let read_len = file.read(&mut mono_stage[..max_in]).unwrap_or(0) & !1;
        let samples = read_len / 2;
        for idx in 0..samples {
            let lo = mono_stage[idx * 2];
            let hi = mono_stage[idx * 2 + 1];
            let out_idx = idx * 4;
            out[out_idx] = lo;
            out[out_idx + 1] = hi;
            out[out_idx + 2] = lo;
            out[out_idx + 3] = hi;
        }
        samples * 4
    } else if format.channels == 2 {
        let max_in = core::cmp::min(out.len() / 3, mono_stage.len()) & !3;
        let read_len = file.read(&mut mono_stage[..max_in]).unwrap_or(0) & !3;
        let frames = read_len / 4;
        for idx in 0..frames {
            let in_idx = idx * 4;
            let b0 = mono_stage[in_idx];
            let b1 = mono_stage[in_idx + 1];
            let b2 = mono_stage[in_idx + 2];
            let b3 = mono_stage[in_idx + 3];
            for rep in 0..3 {
                let out_idx = (idx * 3 + rep) * 4;
                out[out_idx] = b0;
                out[out_idx + 1] = b1;
                out[out_idx + 2] = b2;
                out[out_idx + 3] = b3;
            }
        }
        frames * 12
    } else {
        let max_in = core::cmp::min(out.len() / 6, mono_stage.len()) & !1;
        let read_len = file.read(&mut mono_stage[..max_in]).unwrap_or(0) & !1;
        let samples = read_len / 2;
        for idx in 0..samples {
            let lo = mono_stage[idx * 2];
            let hi = mono_stage[idx * 2 + 1];
            for rep in 0..3 {
                let out_idx = (idx * 3 + rep) * 4;
                out[out_idx] = lo;
                out[out_idx + 1] = hi;
                out[out_idx + 2] = lo;
                out[out_idx + 3] = hi;
            }
        }
        samples * 12
    }
}

fn is_supported_wav(format: WavFormat) -> bool {
    format.audio_format == 1
        && format.bits_per_sample == 16
        && matches!(format.channels, 1 | 2)
        && matches!(format.sample_rate_hz, 16_000 | 48_000)
}

fn playback_sample_rate_hz(input_rate_hz: u32) -> u32 {
    match input_rate_hz {
        16_000 => 48_000,
        _ => input_rate_hz,
    }
}

fn is_wav_name(name: &str) -> bool {
    name.len() >= 4 && name.as_bytes()[name.len() - 4..].eq_ignore_ascii_case(b".WAV")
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

    Text::new("WAV Player", Point::new(24, 30), title_style).draw(display)?;
    Text::new(&ui.title, Point::new(24, 48), body_style).draw(display)?;
    Text::new(&ui.info, Point::new(24, 78), accent_style).draw(display)?;
    Text::new(&ui.footer, Point::new(24, 98), body_style).draw(display)?;

    Ok(())
}
