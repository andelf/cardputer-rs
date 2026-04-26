#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

use core::fmt::Write;

use cardputer_rs::{
    audio::{Es8311, WavFormat, WavParseError, parse_wav_header, wav_header_pcm_mono_16bit},
    board::Board,
    display::build_cardputer_display,
    init_logging,
    keyboard::{Key, SpecialKey, Tca8418Keyboard},
    recording::{
        SaveStats, WaveformState, build_record_file_name, format_bytes_short, kib_per_s,
        read_current_sequence, write_next_sequence,
    },
    recording_decode::decode_pcm16_stereo_average,
    sdcard::{
        SdFile, SdVolumeManager, new_sdcard, new_volume_manager, open_volume0, prepare_sdcard,
    },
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
use embedded_sdmmc::Mode as FileMode;
use esp_backtrace as _;
use esp_hal::{
    Blocking, dma_buffers,
    i2s::master::{Channels, Config as I2sConfig, DataFormat, I2s, I2sRx, I2sTx},
    peripherals,
    time::Rate,
};
use heapless::{String, Vec};
use log::info;

const RECORD_SAMPLE_RATE_HZ: u32 = 16_000;
const PLAYBACK_SAMPLE_RATE_HZ: u32 = 48_000;
const DMA_RX_BYTES: usize = 4 * 4092;
const DMA_TX_BYTES: usize = 4 * 4092;
const WRITE_STAGE_BYTES: usize = 4096;
const HEADER_BYTES: usize = 4096;
const MONO_STAGE_BYTES: usize = DMA_TX_BYTES / 2;
const MAX_WAV_FILES: usize = 64;
const PLAYBACK_VOLUME_PERCENT: u8 = 80;
const MICROPHONE_GAIN_DB: u8 = 24;
const PLAYBACK_NO_PROGRESS_MS: u64 = 500;
const WAVEFORM_WIDTH: usize = 200;
const WAVEFORM_TOP: i32 = 68;
const WAVEFORM_HEIGHT: i32 = 24;

esp_bootloader_esp_idf::esp_app_desc!();

#[derive(Clone, Copy, PartialEq, Eq)]
enum UiMode {
    Browsing,
    Recording,
    Saving,
    Playing,
}

#[derive(Clone)]
struct WavFileEntry {
    name: String<12>,
    size: u32,
}

struct SaveDone {
    file_name: String<12>,
    stats: SaveStats,
}

struct UiState {
    mode: UiMode,
    selected: usize,
    files: Vec<WavFileEntry, MAX_WAV_FILES>,
    file_name: String<12>,
    meter: WaveformState<WAVEFORM_WIDTH>,
    title: String<32>,
    stats_line: String<48>,
    footer_line: String<48>,
}

impl UiState {
    fn new() -> Self {
        Self {
            mode: UiMode::Browsing,
            selected: 0,
            files: Vec::new(),
            file_name: String::new(),
            meter: WaveformState::new(),
            title: String::new(),
            stats_line: String::new(),
            footer_line: String::new(),
        }
    }

    fn selected_file(&self) -> Option<&WavFileEntry> {
        self.files.get(self.selected)
    }

    fn set_recording(&mut self, file_name: &str) {
        self.mode = UiMode::Recording;
        self.file_name.clear();
        let _ = self.file_name.push_str(file_name);
        self.meter.reset();
        self.title.clear();
        let _ = write!(self.title, "REC {}", self.file_name);
        self.stats_line.clear();
        let _ = self.stats_line.push_str("Recording... Enter stop");
        self.footer_line.clear();
        let _ = self.footer_line.push_str("streaming to SD");
    }

    fn set_saving(&mut self) {
        self.mode = UiMode::Saving;
        self.stats_line.clear();
        let _ = self.stats_line.push_str("Finalizing WAV...");
        self.footer_line.clear();
        let _ = self.footer_line.push_str("writing header");
    }

    fn set_playing(&mut self, file_name: &str) {
        self.mode = UiMode::Playing;
        self.title.clear();
        let _ = write!(self.title, "PLAY {}", file_name);
        self.stats_line.clear();
        let _ = self.stats_line.push_str("Playing from SD");
        self.footer_line.clear();
        let _ = self.footer_line.push_str("wait for playback end");
    }

    fn set_browsing_info(&mut self, info: &str, footer: &str) {
        self.mode = UiMode::Browsing;
        self.stats_line.clear();
        let _ = self.stats_line.push_str(info);
        self.footer_line.clear();
        let _ = self.footer_line.push_str(footer);
    }

    fn elapsed_tenths(&self) -> u64 {
        self.meter.elapsed_tenths(RECORD_SAMPLE_RATE_HZ)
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

    let sdcard = new_sdcard(sd_spi, sd_cs);
    prepare_sdcard(&sdcard).expect("failed to initialize SD card");
    let volume_mgr = new_volume_manager(sdcard);
    let mut next_sequence = read_current_sequence(&volume_mgr);

    let mut ui = UiState::new();
    let mut raw = [0u8; DMA_RX_BYTES];
    let mut pcm = [0i16; DMA_RX_BYTES / 4];
    let mut write_stage = [0u8; WRITE_STAGE_BYTES];
    let mut header_buf = [0u8; HEADER_BYTES];
    let mut mono_stage = [0u8; MONO_STAGE_BYTES];

    refresh_file_list(&volume_mgr, &mut ui, &mut header_buf);
    draw_static_ui(&mut display).expect("failed to draw static UI");
    draw_dynamic_ui(&mut display, &ui).expect("failed to draw dynamic UI");

    info!(
        "audio stream+play browser ready, rec={}Hz play={}Hz",
        RECORD_SAMPLE_RATE_HZ, PLAYBACK_SAMPLE_RATE_HZ
    );

    loop {
        while let Some(event) = keyboard.poll_event().expect("keyboard poll failed") {
            if !event.pressed {
                continue;
            }

            match event.key {
                Key::Special(SpecialKey::Enter) if ui.mode == UiMode::Browsing => {
                    let file_name = build_record_file_name(next_sequence);
                    let done = record_stream_to_wav(
                        &volume_mgr,
                        &mut keyboard,
                        &mut raw,
                        &mut pcm,
                        &mut write_stage,
                        &file_name,
                        next_sequence + 1,
                        &mut ui,
                        &mut display,
                    )
                    .await;
                    next_sequence += 1;

                    refresh_file_list(&volume_mgr, &mut ui, &mut header_buf);
                    if let Some(idx) = find_file_index(&ui, done.file_name.as_str()) {
                        ui.selected = idx;
                    }
                    let size = format_bytes_short(done.stats.data_bytes);
                    let mut info = String::<48>::new();
                    let _ = write!(info, "saved {} @ {} KiB/s", size, kib_per_s(done.stats));
                    ui.set_browsing_info(&info, "Arrows file  Tab play  Enter rec");
                    draw_dynamic_ui(&mut display, &ui).expect("failed to draw browse UI");
                }
                Key::Special(SpecialKey::Tab)
                    if ui.mode == UiMode::Browsing && ui.selected_file().is_some() =>
                {
                    let file = ui
                        .selected_file()
                        .cloned()
                        .expect("selected file must exist");
                    let format = inspect_wav_file(&volume_mgr, file.name.as_str(), &mut header_buf);

                    match format {
                        Ok(format) if is_supported_wav(format) => {
                            ui.set_playing(file.name.as_str());
                            draw_dynamic_ui(&mut display, &ui).expect("failed to draw playing UI");

                            let i2c = keyboard.release();
                            let mut codec = Es8311::new(i2c);
                            let timed_out = play_selected_file(
                                &volume_mgr,
                                &mut codec,
                                file.name.as_str(),
                                format,
                                &mut mono_stage,
                            )
                            .await;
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

                            let mut info = String::<48>::new();
                            if timed_out {
                                let _ = write!(info, "playback timeout {}", file.name);
                            } else {
                                let _ = write!(info, "played {}", file.name);
                            }
                            ui.set_browsing_info(&info, "Arrows file  Tab play  Enter rec");
                            draw_dynamic_ui(&mut display, &ui).expect("failed to redraw browse UI");
                        }
                        Ok(_) => {
                            ui.set_browsing_info("unsupported WAV", "Need PCM16 16k/48k");
                            draw_dynamic_ui(&mut display, &ui)
                                .expect("failed to draw unsupported WAV UI");
                        }
                        Err(_) => {
                            ui.set_browsing_info("bad WAV header", "Pick another file");
                            draw_dynamic_ui(&mut display, &ui).expect("failed to draw bad WAV UI");
                        }
                    }
                }
                Key::Special(SpecialKey::Right) | Key::Special(SpecialKey::Up)
                    if ui.mode == UiMode::Browsing && !ui.files.is_empty() =>
                {
                    ui.selected = (ui.selected + 1) % ui.files.len();
                    refresh_browser_info(&volume_mgr, &mut ui, &mut header_buf);
                    draw_dynamic_ui(&mut display, &ui).expect("failed to redraw browser UI");
                }
                Key::Special(SpecialKey::Left) | Key::Special(SpecialKey::Down)
                    if ui.mode == UiMode::Browsing && !ui.files.is_empty() =>
                {
                    ui.selected = if ui.selected == 0 {
                        ui.files.len() - 1
                    } else {
                        ui.selected - 1
                    };
                    refresh_browser_info(&volume_mgr, &mut ui, &mut header_buf);
                    draw_dynamic_ui(&mut display, &ui).expect("failed to redraw browser UI");
                }
                _ => {}
            }
        }

        Timer::after(Duration::from_millis(15)).await;
    }
}

async fn record_stream_to_wav<'a, D>(
    volume_mgr: &'a SdVolumeManager<'a>,
    keyboard: &mut Tca8418Keyboard<cardputer_rs::board::BoardI2c>,
    raw: &mut [u8; DMA_RX_BYTES],
    pcm: &mut [i16; DMA_RX_BYTES / 4],
    write_stage: &mut [u8; WRITE_STAGE_BYTES],
    file_name: &str,
    next_sequence: u32,
    ui: &mut UiState,
    display: &mut D,
) -> SaveDone
where
    D: DrawTarget<Color = Rgb565>,
    D::Error: core::fmt::Debug,
{
    ui.set_recording(file_name);
    draw_dynamic_ui(display, ui).expect("failed to draw recording UI");

    let volume = volume_mgr
        .open_volume(embedded_sdmmc::VolumeIdx(0))
        .expect("failed to open SD volume 0 for record");
    let root_dir_write = volume
        .open_root_dir()
        .expect("failed to open SD root directory for record");
    write_next_sequence(&root_dir_write, next_sequence);
    let wav_file = root_dir_write
        .open_file_in_dir(file_name, FileMode::ReadWriteCreateOrTruncate)
        .expect("failed to open output WAV file");
    let placeholder = wav_header_pcm_mono_16bit(RECORD_SAMPLE_RATE_HZ, 0);
    wav_file
        .write(&placeholder)
        .expect("failed to write placeholder header");

    let started = Instant::now();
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

    let mut total_samples = 0usize;
    let mut chunks = 0usize;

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

            if sample_count > 0 {
                ui.meter.push_samples(&pcm[..sample_count]);
                total_samples += sample_count;
                chunks += 1;

                for chunk in pcm[..sample_count].chunks(write_stage.len() / 2) {
                    for (sample, out) in chunk.iter().zip(write_stage.chunks_exact_mut(2)) {
                        out.copy_from_slice(&sample.to_le_bytes());
                    }
                    wav_file
                        .write(&write_stage[..chunk.len() * 2])
                        .expect("failed to append WAV chunk");
                }
                draw_dynamic_ui(display, ui).expect("failed to redraw recording UI");
            }
        }

        if stop_requested {
            break;
        }

        Timer::after(Duration::from_millis(2)).await;
    }

    drop(transfer);
    drop(i2s_rx);

    ui.set_saving();
    draw_dynamic_ui(display, ui).expect("failed to draw saving UI");

    let data_bytes = (total_samples * 2) as u32;
    let final_header = wav_header_pcm_mono_16bit(RECORD_SAMPLE_RATE_HZ, data_bytes);
    wav_file
        .seek_from_start(0)
        .expect("failed to seek WAV header");
    wav_file
        .write(&final_header)
        .expect("failed to rewrite WAV header");
    wav_file.flush().expect("failed to flush WAV file");

    SaveDone {
        file_name: {
            let mut name = String::<12>::new();
            let _ = name.push_str(file_name);
            name
        },
        stats: SaveStats {
            data_bytes,
            elapsed_ms: started.elapsed().as_millis(),
            chunks,
        },
    }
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
    sample_rate_hz: u32,
) -> I2sTx<'static, Blocking> {
    let tx_i2s = I2s::new(
        unsafe { peripherals::I2S1::steal() },
        unsafe { peripherals::DMA_CH1::steal() },
        I2sConfig::new_tdm_philips()
            .with_sample_rate(Rate::from_hz(playback_sample_rate_hz(sample_rate_hz)))
            .with_data_format(DataFormat::Data16Channel16)
            .with_channels(Channels::STEREO),
    )
    .expect("failed to create I2S1");

    tx_i2s
        .i2s_tx
        .with_bclk(unsafe { peripherals::GPIO41::steal() })
        .with_ws(unsafe { peripherals::GPIO43::steal() })
        .with_dout(unsafe { peripherals::GPIO42::steal() })
        .build(tx_descriptors)
}

async fn play_selected_file<'a>(
    volume_mgr: &'a SdVolumeManager<'a>,
    codec: &mut Es8311<cardputer_rs::board::BoardI2c>,
    file_name: &str,
    format: WavFormat,
    mono_stage: &mut [u8],
) -> bool {
    let (_, _, tx_buffer, tx_descriptors) = dma_buffers!(0, DMA_TX_BYTES);
    let mut i2s_tx = build_playback_i2s(tx_descriptors, format.sample_rate_hz);
    let raw_volume = open_volume0(volume_mgr).to_raw_volume();
    let root_dir = volume_mgr
        .open_root_dir(raw_volume)
        .expect("failed to open root dir for playback");
    let file = volume_mgr
        .open_file_in_dir(root_dir, file_name, FileMode::ReadOnly)
        .expect("failed to open selected WAV")
        .to_file(volume_mgr);
    file.seek_from_start(format.data_offset)
        .expect("failed to seek WAV payload");

    apply_speaker_rate(codec, &format).expect("failed to configure speaker path");
    let initial = fill_tx_buffer(&file, format, tx_buffer, mono_stage);
    if initial == 0 {
        return false;
    }

    let mut transfer = i2s_tx
        .write_dma_circular(tx_buffer)
        .expect("failed to start playback DMA");
    let mut eof_seen = false;
    let mut last_progress = Instant::now();
    let mut timed_out = false;

    loop {
        let available = transfer.available().expect("failed to query playback DMA");
        if available > 0 {
            let written = transfer
                .push_with(|buffer| fill_tx_buffer(&file, format, buffer, mono_stage))
                .expect("failed to push playback data");
            if written > 0 {
                last_progress = Instant::now();
            } else {
                eof_seen = true;
            }
            if eof_seen && file.is_eof() {
                break;
            }
        }

        if last_progress.elapsed() >= Duration::from_millis(PLAYBACK_NO_PROGRESS_MS) {
            timed_out = true;
            break;
        }

        Timer::after(Duration::from_millis(1)).await;
    }

    drop(transfer);
    drop(i2s_tx);
    drop(file);
    volume_mgr.close_dir(root_dir).ok();
    volume_mgr.close_volume(raw_volume).ok();
    timed_out
}

fn refresh_file_list<'a>(
    volume_mgr: &'a SdVolumeManager<'a>,
    ui: &mut UiState,
    header_buf: &mut [u8; HEADER_BYTES],
) {
    ui.files.clear();
    let raw_volume = open_volume0(volume_mgr).to_raw_volume();
    let root_dir = volume_mgr
        .open_root_dir(raw_volume)
        .expect("failed to open root dir for browser");
    let _ = volume_mgr.iterate_dir(root_dir, |entry| {
        if entry.attributes.is_directory() {
            return;
        }
        let mut name = String::<12>::new();
        let _ = write!(name, "{}", entry.name);
        if !is_wav_name(name.as_str()) {
            return;
        }
        let _ = ui.files.push(WavFileEntry {
            name,
            size: entry.size,
        });
    });
    volume_mgr.close_dir(root_dir).ok();
    volume_mgr.close_volume(raw_volume).ok();

    if ui.files.is_empty() {
        ui.selected = 0;
    } else if ui.selected >= ui.files.len() {
        ui.selected = ui.files.len() - 1;
    }
    refresh_browser_info(volume_mgr, ui, header_buf);
}

fn refresh_browser_info<'a>(
    volume_mgr: &'a SdVolumeManager<'a>,
    ui: &mut UiState,
    header_buf: &mut [u8; HEADER_BYTES],
) {
    ui.mode = UiMode::Browsing;
    ui.title.clear();
    ui.file_name.clear();

    if ui.files.is_empty() {
        let _ = ui.title.push_str("No WAV files");
        ui.stats_line.clear();
        let _ = ui.stats_line.push_str("Enter to record");
        ui.footer_line.clear();
        let _ = ui.footer_line.push_str("New file each time");
        return;
    }

    let file = ui.selected_file().cloned().expect("file must exist");
    ui.file_name = file.name.clone();
    let size = format_bytes_short(file.size);
    let _ = write!(
        ui.title,
        "[{}/{}] {}",
        ui.selected + 1,
        ui.files.len(),
        file.name
    );

    let result = inspect_wav_file(volume_mgr, file.name.as_str(), header_buf);
    match result {
        Ok(format) if is_supported_wav(format) => {
            let channels = if format.channels == 1 {
                "mono"
            } else {
                "stereo"
            };
            ui.stats_line.clear();
            let _ = write!(
                ui.stats_line,
                "{} {} {}b {}",
                format.sample_rate_hz, channels, format.bits_per_sample, size
            );
            ui.footer_line.clear();
            let _ = ui.footer_line.push_str("Arrows file  Tab play  Enter rec");
        }
        Ok(_) => {
            ui.stats_line.clear();
            let _ = write!(ui.stats_line, "{} unsupported", size);
            ui.footer_line.clear();
            let _ = ui.footer_line.push_str("Need PCM16 16k/48k");
        }
        Err(_) => {
            ui.stats_line.clear();
            let _ = write!(ui.stats_line, "{} bad header", size);
            ui.footer_line.clear();
            let _ = ui.footer_line.push_str("Pick another file");
        }
    }
}

fn find_file_index(ui: &UiState, file_name: &str) -> Option<usize> {
    ui.files
        .iter()
        .position(|entry| entry.name.as_str() == file_name)
}

fn inspect_wav_file<'a>(
    volume_mgr: &'a SdVolumeManager<'a>,
    name: &str,
    header_buf: &mut [u8; HEADER_BYTES],
) -> Result<WavFormat, WavParseError> {
    let len = read_wav_prefix(volume_mgr, name, header_buf);
    parse_wav_header(&header_buf[..len])
}

fn read_wav_prefix<'a>(
    volume_mgr: &'a SdVolumeManager<'a>,
    name: &str,
    header_buf: &mut [u8; HEADER_BYTES],
) -> usize {
    let raw_volume = open_volume0(volume_mgr).to_raw_volume();
    let root_dir = volume_mgr
        .open_root_dir(raw_volume)
        .expect("failed to open root dir for probe");
    let file = volume_mgr
        .open_file_in_dir(root_dir, name, FileMode::ReadOnly)
        .expect("failed to open WAV for probe")
        .to_file(volume_mgr);
    let len = file.read(header_buf).unwrap_or(0);
    drop(file);
    volume_mgr.close_dir(root_dir).ok();
    volume_mgr.close_volume(raw_volume).ok();
    len
}

fn apply_speaker_rate(
    codec: &mut Es8311<cardputer_rs::board::BoardI2c>,
    format: &WavFormat,
) -> Result<(), <cardputer_rs::board::BoardI2c as embedded_hal::i2c::ErrorType>::Error> {
    let _ = format;
    codec.init_speaker_path()?;
    codec.set_output_volume(PLAYBACK_VOLUME_PERCENT)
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
        16_000 => PLAYBACK_SAMPLE_RATE_HZ,
        _ => input_rate_hz,
    }
}

fn is_wav_name(name: &str) -> bool {
    name.len() >= 4 && name.as_bytes()[name.len() - 4..].eq_ignore_ascii_case(b".WAV")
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

    Rectangle::new(Point::new(8, 6), Size::new(224, 121))
        .into_styled(frame_style)
        .draw(display)?;

    Rectangle::new(Point::new(12, 14), Size::new(6, 100))
        .into_styled(PrimitiveStyle::with_fill(Rgb565::GREEN))
        .draw(display)?;

    Text::new("Rec Stream Play", Point::new(24, 28), title_style).draw(display)?;
    Line::new(Point::new(18, 58), Point::new(220, 58))
        .into_styled(PrimitiveStyle::with_stroke(Rgb565::MAGENTA, 1))
        .draw(display)?;
    Text::new(
        "Enter rec  Arrows file  Tab play",
        Point::new(24, 102),
        body_style,
    )
    .draw(display)?;

    Ok(())
}

fn draw_dynamic_ui<D>(display: &mut D, ui: &UiState) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let body_style = MonoTextStyle::new(&FONT_6X10, Rgb565::WHITE);
    let status_style = MonoTextStyle::new(&FONT_6X10, Rgb565::CYAN);

    Rectangle::new(Point::new(24, 32), Size::new(180, 12))
        .into_styled(PrimitiveStyle::with_fill(Rgb565::new(1, 6, 8)))
        .draw(display)?;
    Rectangle::new(Point::new(24, 46), Size::new(180, 12))
        .into_styled(PrimitiveStyle::with_fill(Rgb565::new(1, 6, 8)))
        .draw(display)?;
    Rectangle::new(Point::new(24, 106), Size::new(180, 18))
        .into_styled(PrimitiveStyle::with_fill(Rgb565::BLACK))
        .draw(display)?;

    Text::new(&ui.title, Point::new(24, 42), body_style).draw(display)?;

    let mut line = String::<48>::new();
    let _ = write!(
        line,
        "{} {}.{}s peak:{}",
        mode_label(ui.mode),
        ui.elapsed_tenths() / 10,
        ui.elapsed_tenths() % 10,
        ui.meter.peak_abs
    );
    Text::new(&line, Point::new(24, 56), status_style).draw(display)?;
    Text::new(&ui.stats_line, Point::new(24, 112), body_style).draw(display)?;
    Text::new(&ui.footer_line, Point::new(24, 122), body_style).draw(display)?;

    draw_waveform(display, ui)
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

fn mode_label(mode: UiMode) -> &'static str {
    match mode {
        UiMode::Browsing => "browse",
        UiMode::Recording => "rec",
        UiMode::Saving => "save",
        UiMode::Playing => "play",
    }
}
