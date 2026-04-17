#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

use core::fmt::Write;

use cardputer_rs::{
    audio::{Es8311, WAV_HEADER_LEN, wav_header_pcm_mono_16bit},
    board::pins,
    init_logging,
    keyboard::{Key, SpecialKey, Tca8418Keyboard},
    sdcard::{SdFatCard, SdSpiDevice, new_volume_manager, sd_spi_config},
};
use display_interface_spi::SPIInterface;
use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, Timer};
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_10X20, ascii::FONT_6X10},
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{Line, PrimitiveStyle, PrimitiveStyleBuilder, Rectangle},
    text::Text,
};
use embedded_hal_bus::spi::ExclusiveDevice;
use embedded_sdmmc::{Mode as FileMode, VolumeIdx};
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
const RECORD_SECONDS: u32 = 5;
const TARGET_SAMPLES: usize = (SAMPLE_RATE_HZ as usize) * (RECORD_SECONDS as usize);
const RECORD_SEQ_FILE: &str = "RECSEQ.TXT";
const WAVEFORM_WIDTH: usize = 200;
const WAVEFORM_TOP: i32 = 64;
const WAVEFORM_HEIGHT: i32 = 22;
const DMA_RX_BYTES: usize = 4 * 4092;
const UI_REFRESH_MS: u64 = 50;
static mut RECORDING_PCM: [i16; TARGET_SAMPLES] = [0; TARGET_SAMPLES];

esp_bootloader_esp_idf::esp_app_desc!();

#[derive(Clone, Copy, PartialEq, Eq)]
enum UiMode {
    Idle,
    Recording,
    Saving,
    Done,
}

struct RecordUi {
    mode: UiMode,
    waveform: [i16; WAVEFORM_WIDTH],
    newest_sample: i16,
    peak_abs: i16,
    samples_written: usize,
    file_name: String<12>,
    message: String<40>,
}

#[derive(Clone, Copy)]
struct SaveStats {
    data_bytes: u32,
    elapsed_ms: u64,
    chunks: usize,
}

impl RecordUi {
    fn new() -> Self {
        let mut ui = Self {
            mode: UiMode::Idle,
            waveform: [0; WAVEFORM_WIDTH],
            newest_sample: 0,
            peak_abs: 1,
            samples_written: 0,
            file_name: String::new(),
            message: String::new(),
        };
        let _ = ui.message.push_str("Enter starts recording");
        ui
    }

    fn start_recording(&mut self, file_name: &str) {
        self.mode = UiMode::Recording;
        self.waveform.fill(0);
        self.newest_sample = 0;
        self.peak_abs = 1;
        self.samples_written = 0;
        self.file_name.clear();
        let _ = self.file_name.push_str(file_name);
        self.message.clear();
        let _ = self.message.push_str("Recording... Enter stops");
    }

    fn set_saving(&mut self) {
        self.mode = UiMode::Saving;
        self.message.clear();
        let _ = self.message.push_str("Saving WAV to SD");
    }

    fn set_done(&mut self, file_name: &str, stats: SaveStats) {
        self.mode = UiMode::Done;
        self.file_name.clear();
        let _ = self.file_name.push_str(file_name);
        self.message.clear();
        let kib_per_s = if stats.elapsed_ms == 0 {
            0
        } else {
            ((u64::from(stats.data_bytes) * 1000) / stats.elapsed_ms) / 1024
        };
        let _ = write!(self.message, "Saved {} KiB/s", kib_per_s);
    }

    fn push_samples(&mut self, pcm: &[i16]) {
        for &sample in pcm {
            self.waveform.rotate_left(1);
            self.waveform[WAVEFORM_WIDTH - 1] = sample;
            self.newest_sample = sample;
            self.peak_abs = self.peak_abs.max(sample.saturating_abs());
        }

        self.samples_written += pcm.len();
        self.peak_abs = self.peak_abs.saturating_sub((self.peak_abs / 32).max(1));
        self.peak_abs = self.peak_abs.max(1);
    }

    fn progress_percent(&self) -> u32 {
        ((self.samples_written as u64 * 100) / (TARGET_SAMPLES as u64)) as u32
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
    let _backlight =
        Output::new(peripherals.GPIO38, Level::High, OutputConfig::default());

    let rst = Output::new(peripherals.GPIO33, Level::High, OutputConfig::default());
    let dc = Output::new(peripherals.GPIO34, Level::Low, OutputConfig::default());
    let cs = Output::new(peripherals.GPIO37, Level::Low, OutputConfig::default());

    let lcd_spi: Spi<'_, Blocking> = Spi::new(
        peripherals.SPI3,
        SpiConfig::default()
            .with_frequency(Rate::from_mhz(40))
            .with_mode(Mode::_0),
    )
    .expect("failed to create SPI3")
    .with_sck(peripherals.GPIO36)
    .with_mosi(peripherals.GPIO35);

    let lcd_device = ExclusiveDevice::new_no_delay(lcd_spi, cs)
        .expect("failed to build exclusive LCD SPI device");
    let di = SPIInterface::new(lcd_device, dc);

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

    let mut keyboard = Tca8418Keyboard::new(i2c);
    keyboard.init().expect("failed to init TCA8418 keyboard");
    while keyboard
        .poll_event()
        .expect("failed to drain keyboard startup events")
        .is_some()
    {}

    let sd_spi: Spi<'_, Blocking> = Spi::new(peripherals.SPI2, sd_spi_config())
        .expect("failed to create SPI2")
        .with_sck(peripherals.GPIO40)
        .with_mosi(peripherals.GPIO14)
        .with_miso(peripherals.GPIO39);
    let sd_cs = Output::new(peripherals.GPIO12, Level::High, OutputConfig::default());
    let sd_device = SdSpiDevice::new(sd_spi, sd_cs, Delay::new())
        .expect("failed to build exclusive SPI device for SD");
    let sdcard: SdFatCard<'_> = embedded_sdmmc::SdCard::new(sd_device, Delay::new());
    let volume_mgr = new_volume_manager(sdcard);
    let mut next_sequence = current_sequence(&volume_mgr);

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

    info!(
        "audio wav key record ready, i2s(bclk={} ws={} codec_in={} codec_out={} rx_din={}) sd(cs={} mosi={} miso={} clk={}) rate={}Hz max_duration={}s",
        pins::AUDIO_BCLK,
        pins::AUDIO_LRCK,
        pins::AUDIO_TO_CODEC,
        pins::AUDIO_FROM_CODEC,
        pins::AUDIO_FROM_CODEC,
        pins::SD_CS,
        pins::SD_MOSI,
        pins::SD_MISO,
        pins::SD_CLK,
        SAMPLE_RATE_HZ,
        RECORD_SECONDS
    );

    let mut ui = RecordUi::new();
    let recording = unsafe { &mut *core::ptr::addr_of_mut!(RECORDING_PCM) };
    let mut raw = [0u8; DMA_RX_BYTES];
    let mut pcm = [0i16; DMA_RX_BYTES / 4];
    let mut ui_dirty = true;
    let mut active_file_name = String::<12>::new();

    draw_static_ui(&mut display).expect("failed to draw static audio UI");

    loop {
        if ui_dirty {
            draw_dynamic_ui(&mut display, &ui).expect("failed to draw dynamic audio UI");
            ui_dirty = false;
        }

        match ui.mode {
            UiMode::Idle | UiMode::Done => {
                while let Some(event) = keyboard.poll_event().expect("keyboard poll failed") {
                    if event.pressed && event.key == Key::Special(SpecialKey::Enter) {
                        let file_name = build_record_file_name(next_sequence);
                        next_sequence += 1;
                        active_file_name.clear();
                        let _ = active_file_name.push_str(file_name.as_str());
                        ui.start_recording(file_name.as_str());
                        ui_dirty = true;
                        info!("recording started: {}", file_name);
                        draw_dynamic_ui(&mut display, &ui).expect("failed to draw record start");
                        ui_dirty = false;

                        while keyboard
                            .poll_event()
                            .expect("failed to drain start key events")
                            .is_some()
                        {}

                        {
                            let mut transfer = i2s_rx
                                .read_dma_circular(&mut rx_buffer)
                                .expect("failed to start circular I2S RX DMA");

                            let available = transfer.available().unwrap_or(0);
                            if available > 0 {
                                let to_drop = available.min(raw.len());
                                let _ = transfer
                                    .pop(&mut raw[..to_drop])
                                    .expect("failed to flush pre-roll I2S samples");
                            }

                            while ui.samples_written < TARGET_SAMPLES {
                                let mut stop_requested = false;
                                while let Some(event) =
                                    keyboard.poll_event().expect("keyboard poll failed")
                                {
                                    if event.pressed
                                        && event.key == Key::Special(SpecialKey::Enter)
                                    {
                                        stop_requested = true;
                                        break;
                                    }
                                }

                                let available = transfer.available().unwrap_or(0);
                                if available > 0 {
                                    let popped = transfer
                                        .pop(&mut raw[..available])
                                        .expect("failed to pop I2S samples");
                                    let sample_count =
                                        decode_pcm16_stereo_peak(&raw[..popped], &mut pcm);
                                    let remaining =
                                        TARGET_SAMPLES.saturating_sub(ui.samples_written);
                                    let write_count = sample_count.min(remaining);
                                    if write_count > 0 {
                                        let start = ui.samples_written;
                                        let end = start + write_count;
                                        recording[start..end]
                                            .copy_from_slice(&pcm[..write_count]);
                                        ui.push_samples(&pcm[..write_count]);
                                        draw_dynamic_ui(&mut display, &ui)
                                            .expect("failed to update recording UI");
                                    }
                                }

                                if stop_requested {
                                    break;
                                }

                                Timer::after(Duration::from_millis(UI_REFRESH_MS)).await;
                            }
                        }

                        ui.set_saving();
                        ui_dirty = true;
                        info!("recording stopping at {} samples", ui.samples_written);
                        break;
                    }
                }
                Timer::after(Duration::from_millis(30)).await;
            }
            UiMode::Recording => Timer::after(Duration::from_millis(UI_REFRESH_MS)).await,
            UiMode::Saving => {
                let samples_written = ui.samples_written;
                let save_stats =
                    save_wav_to_sd(&volume_mgr, active_file_name.as_str(), &recording[..samples_written]);
                write_sequence(&volume_mgr, next_sequence);
                ui.set_done(active_file_name.as_str(), save_stats);
                ui_dirty = true;
                let kib_per_s = if save_stats.elapsed_ms == 0 {
                    0
                } else {
                    ((u64::from(save_stats.data_bytes) * 1000) / save_stats.elapsed_ms) / 1024
                };
                info!(
                    "saved {} mono samples to {} ({} bytes payload, {} bytes total, write={}ms, ~{} KiB/s, chunks={})",
                    samples_written,
                    active_file_name,
                    save_stats.data_bytes,
                    save_stats.data_bytes + WAV_HEADER_LEN as u32,
                    save_stats.elapsed_ms,
                    kib_per_s,
                    save_stats.chunks
                );
            }
        }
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

fn current_sequence(volume_mgr: &cardputer_rs::sdcard::SdVolumeManager<'_>) -> u32 {
    let volume = volume_mgr
        .open_volume(VolumeIdx(0))
        .expect("failed to open SD volume 0");
    let root_dir = volume
        .open_root_dir()
        .expect("failed to open SD root directory");
    read_next_sequence(&root_dir)
}

fn write_sequence(volume_mgr: &cardputer_rs::sdcard::SdVolumeManager<'_>, next: u32) {
    let volume = volume_mgr
        .open_volume(VolumeIdx(0))
        .expect("failed to open SD volume 0");
    let root_dir = volume
        .open_root_dir()
        .expect("failed to open SD root directory");
    write_next_sequence(&root_dir, next);
}

fn read_next_sequence(
    root_dir: &embedded_sdmmc::Directory<
        '_,
        SdFatCard<'_>,
        cardputer_rs::sdcard::FixedTimeSource,
        { cardputer_rs::sdcard::MAX_OPEN_DIRS },
        { cardputer_rs::sdcard::MAX_OPEN_FILES },
        { cardputer_rs::sdcard::MAX_OPEN_VOLUMES },
    >,
) -> u32 {
    let file = match root_dir.open_file_in_dir(RECORD_SEQ_FILE, FileMode::ReadOnly) {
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

fn write_next_sequence(
    root_dir: &embedded_sdmmc::Directory<
        '_,
        SdFatCard<'_>,
        cardputer_rs::sdcard::FixedTimeSource,
        { cardputer_rs::sdcard::MAX_OPEN_DIRS },
        { cardputer_rs::sdcard::MAX_OPEN_FILES },
        { cardputer_rs::sdcard::MAX_OPEN_VOLUMES },
    >,
    next: u32,
) {
    let file = root_dir
        .open_file_in_dir(RECORD_SEQ_FILE, FileMode::ReadWriteCreateOrTruncate)
        .expect("failed to open sequence file");
    let mut buf = String::<16>::new();
    let _ = write!(buf, "{}", next);
    file.write(buf.as_bytes())
        .expect("failed to write sequence file");
    file.flush().expect("failed to flush sequence file");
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

fn build_record_file_name(sequence: u32) -> String<12> {
    let mut name = String::<12>::new();
    let _ = write!(name, "REC{:04}.WAV", sequence % 10_000);
    name
}

fn save_wav_to_sd(
    volume_mgr: &cardputer_rs::sdcard::SdVolumeManager<'_>,
    file_name: &str,
    samples: &[i16],
) -> SaveStats {
    let started = Instant::now();
    let volume = volume_mgr
        .open_volume(VolumeIdx(0))
        .expect("failed to reopen SD volume 0");
    let root_dir = volume
        .open_root_dir()
        .expect("failed to reopen SD root directory");
    let wav_file = root_dir
        .open_file_in_dir(file_name, FileMode::ReadWriteCreateOrTruncate)
        .expect("failed to open WAV file");

    let data_bytes = (samples.len() * 2) as u32;
    let header = wav_header_pcm_mono_16bit(SAMPLE_RATE_HZ, data_bytes);
    wav_file.write(&header).expect("failed to write WAV header");

    let mut chunk_bytes = [0u8; 4096];
    let mut chunks = 0usize;
    for chunk in samples.chunks(chunk_bytes.len() / 2) {
        for (sample, out) in chunk.iter().zip(chunk_bytes.chunks_exact_mut(2)) {
            out.copy_from_slice(&sample.to_le_bytes());
        }
        wav_file
            .write(&chunk_bytes[..chunk.len() * 2])
            .expect("failed to append WAV data");
        chunks += 1;
    }

    wav_file.flush().expect("failed to flush WAV file");
    SaveStats {
        data_bytes,
        elapsed_ms: started.elapsed().as_millis(),
        chunks,
    }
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

    Text::new("Record To SD", Point::new(24, 28), title_style).draw(display)?;
    Line::new(Point::new(18, 58), Point::new(220, 58))
        .into_styled(PrimitiveStyle::with_stroke(Rgb565::new(22, 0, 28), 1))
        .draw(display)?;
    Text::new("Speak near the mic", Point::new(24, 98), body_style).draw(display)?;

    Ok(())
}

fn draw_dynamic_ui<D>(display: &mut D, ui: &RecordUi) -> Result<(), D::Error>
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

    Text::new(&ui.file_name, Point::new(24, 40), body_style).draw(display)?;
    Text::new(&ui.message, Point::new(24, 56), status_style).draw(display)?;

    let mut footer = String::<64>::new();
    let _ = write!(
        footer,
        "{} / {} s {}",
        ui.samples_written / SAMPLE_RATE_HZ as usize,
        RECORD_SECONDS as usize,
        match ui.mode {
            UiMode::Idle => "idle",
            UiMode::Recording => "recording",
            UiMode::Saving => "saving",
            UiMode::Done => "saved",
        }
    );
    Text::new(&footer, Point::new(24, 112), body_style).draw(display)?;

    let mut peak_line = String::<64>::new();
    let _ = write!(
        peak_line,
        "{}% peak:{}",
        ui.progress_percent(),
        ui.peak_abs
    );
    Text::new(&peak_line, Point::new(24, 122), body_style).draw(display)?;

    if ui.mode == UiMode::Idle {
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
        Point::new(20 + WAVEFORM_WIDTH as i32 - 1, WAVEFORM_TOP + WAVEFORM_HEIGHT / 2),
    )
    .into_styled(PrimitiveStyle::with_stroke(Rgb565::new(10, 22, 14), 1))
    .draw(display)
}

fn draw_waveform<D>(display: &mut D, ui: &RecordUi) -> Result<(), D::Error>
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
