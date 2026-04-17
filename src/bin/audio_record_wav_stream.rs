#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

use core::fmt::Write;

use cardputer_rs::{
    audio::{Es8311, wav_header_pcm_mono_16bit},
    board::pins,
    init_logging,
    keyboard::{Key, SpecialKey, Tca8418Keyboard},
    sdcard::{SdFatCard, SdSpiDevice, SdVolumeManager, new_volume_manager, sd_spi_config},
};
use display_interface_spi::SPIInterface;
use embassy_executor::Spawner;
use embassy_sync::{
    blocking_mutex::raw::CriticalSectionRawMutex,
    channel::Channel,
    signal::Signal,
};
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
const RECORD_SEQ_FILE: &str = "RECSEQ.TXT";
const DMA_RX_BYTES: usize = 4 * 4092;
const BUFFER_COUNT: usize = 2;
const BUFFER_SAMPLES: usize = 6144;
const WRITE_STAGE_BYTES: usize = 4096;
const WAVEFORM_WIDTH: usize = 200;
const WAVEFORM_TOP: i32 = 68;
const WAVEFORM_HEIGHT: i32 = 24;

static FREE_BUFFERS: Channel<CriticalSectionRawMutex, u8, BUFFER_COUNT> = Channel::new();
static FILLED_BUFFERS: Channel<CriticalSectionRawMutex, WriterMsg, BUFFER_COUNT> = Channel::new();
static START_RECORD: Signal<CriticalSectionRawMutex, RecordStart> = Signal::new();
static SAVE_DONE: Signal<CriticalSectionRawMutex, SaveStats> = Signal::new();
static mut AUDIO_BUFFERS: [[i16; BUFFER_SAMPLES]; BUFFER_COUNT] = [[0; BUFFER_SAMPLES]; BUFFER_COUNT];

esp_bootloader_esp_idf::esp_app_desc!();

#[derive(Clone, Copy, PartialEq, Eq)]
enum UiMode {
    Idle,
    Recording,
    Saving,
    Done,
}

#[derive(Clone, Copy)]
struct SaveStats {
    data_bytes: u32,
    elapsed_ms: u64,
    chunks: usize,
}

#[derive(Clone, Copy)]
enum WriterMsg {
    Data { buffer_idx: u8, sample_len: usize },
    Finish,
}

struct RecordStart {
    file_name: String<12>,
    next_sequence: u32,
}

struct UiState {
    mode: UiMode,
    file_name: String<12>,
    waveform: [i16; WAVEFORM_WIDTH],
    newest_sample: i16,
    peak_abs: i16,
    samples_recorded: u64,
    stats_line: String<48>,
    footer_line: String<48>,
}

impl UiState {
    fn new() -> Self {
        let mut this = Self {
            mode: UiMode::Idle,
            file_name: String::new(),
            waveform: [0; WAVEFORM_WIDTH],
            newest_sample: 0,
            peak_abs: 1,
            samples_recorded: 0,
            stats_line: String::new(),
            footer_line: String::new(),
        };
        let _ = this.stats_line.push_str("Press Enter to start");
        let _ = this.footer_line.push_str("2buf stream writer");
        this
    }

    fn reset_for_recording(&mut self, file_name: &str) {
        self.mode = UiMode::Recording;
        self.file_name.clear();
        let _ = self.file_name.push_str(file_name);
        self.waveform.fill(0);
        self.newest_sample = 0;
        self.peak_abs = 1;
        self.samples_recorded = 0;
        self.stats_line.clear();
        let _ = self.stats_line.push_str("Recording... Enter to stop");
        self.footer_line.clear();
        let _ = self.footer_line.push_str("Streaming to WAV");
    }

    fn push_samples(&mut self, pcm: &[i16]) {
        for &sample in pcm {
            self.waveform.rotate_left(1);
            self.waveform[WAVEFORM_WIDTH - 1] = sample;
            self.newest_sample = sample;
            self.peak_abs = self.peak_abs.max(sample.saturating_abs());
        }
        self.samples_recorded += pcm.len() as u64;
        self.peak_abs = self.peak_abs.saturating_sub((self.peak_abs / 32).max(1));
        self.peak_abs = self.peak_abs.max(1);
    }

    fn set_saving(&mut self) {
        self.mode = UiMode::Saving;
        self.stats_line.clear();
        let _ = self.stats_line.push_str("Saving WAV to SD...");
    }

    fn set_done(&mut self, stats: SaveStats) {
        self.mode = UiMode::Done;
        self.stats_line.clear();
        let kib_per_s = if stats.elapsed_ms == 0 {
            0
        } else {
            ((u64::from(stats.data_bytes) * 1000) / stats.elapsed_ms) / 1024
        };
        let data_size = format_bytes_short(stats.data_bytes);
        let _ = write!(
            self.stats_line,
            "{} @ {} KiB/s",
            data_size,
            kib_per_s
        );
        self.footer_line.clear();
        let _ = write!(
            self.footer_line,
            "{} chunks, Enter again",
            stats.chunks
        );
    }

    fn elapsed_tenths(&self) -> u64 {
        (self.samples_recorded * 10) / u64::from(SAMPLE_RATE_HZ)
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
        .expect("keyboard poll failed during startup drain")
        .is_some()
    {}

    let sd_spi: Spi<'static, Blocking> = Spi::new(peripherals.SPI2, sd_spi_config())
        .expect("failed to create SPI2")
        .with_sck(peripherals.GPIO40)
        .with_mosi(peripherals.GPIO14)
        .with_miso(peripherals.GPIO39);
    let sd_cs = Output::new(peripherals.GPIO12, Level::High, OutputConfig::default());
    let sd_device = SdSpiDevice::new(sd_spi, sd_cs, Delay::new())
        .expect("failed to build exclusive SPI device for SD");
    let sdcard: SdFatCard<'static> = embedded_sdmmc::SdCard::new(sd_device, Delay::new());
    let volume_mgr: SdVolumeManager<'static> = new_volume_manager(sdcard);
    let mut next_sequence = read_current_sequence(&volume_mgr);

    spawner
        .spawn(writer_task(volume_mgr))
        .expect("failed to spawn writer task");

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
        "audio wav stream ui ready, keyboard int={} i2s rx_din={} sd cs={}",
        pins::KEYBOARD_INT,
        pins::AUDIO_FROM_CODEC,
        pins::SD_CS
    );

    let mut ui = UiState::new();
    draw_static_ui(&mut display).expect("failed to draw static UI");
    draw_dynamic_ui(&mut display, &ui).expect("failed to draw dynamic UI");

    let mut raw = [0u8; DMA_RX_BYTES];
    let mut pcm = [0i16; DMA_RX_BYTES / 4];
    let mut ui_dirty = false;

    loop {
        while let Some(event) = keyboard.poll_event().expect("keyboard poll failed") {
            if !event.pressed {
                continue;
            }

            match event.key {
                Key::Special(SpecialKey::Enter) => match ui.mode {
                    UiMode::Idle | UiMode::Done => {
                        let file_name = build_record_file_name(next_sequence);
                        next_sequence += 1;
                        prepare_session_channels();
                        START_RECORD.signal(RecordStart {
                            file_name: file_name.clone(),
                            next_sequence,
                        });
                        ui.reset_for_recording(file_name.as_str());
                        ui_dirty = true;
                        info!("recording started: {}", file_name);

                        draw_dynamic_ui(&mut display, &ui)
                            .expect("failed to draw recording start UI");
                        ui_dirty = false;

                        while keyboard
                            .poll_event()
                            .expect("failed to drain start key events")
                            .is_some()
                        {}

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

                        let mut current_idx = FREE_BUFFERS.receive().await;
                        let mut current_fill = 0usize;

                        loop {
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

                                let mut src_offset = 0usize;
                                while src_offset < sample_count {
                                    let remaining_buf = BUFFER_SAMPLES - current_fill;
                                    let to_copy = (sample_count - src_offset).min(remaining_buf);

                                    let dst = buffer_mut(current_idx);
                                    dst[current_fill..current_fill + to_copy]
                                        .copy_from_slice(
                                            &pcm[src_offset..src_offset + to_copy],
                                        );
                                    ui.push_samples(&pcm[src_offset..src_offset + to_copy]);

                                    current_fill += to_copy;
                                    src_offset += to_copy;

                                    if current_fill == BUFFER_SAMPLES {
                                        FILLED_BUFFERS
                                            .send(WriterMsg::Data {
                                                buffer_idx: current_idx,
                                                sample_len: current_fill,
                                            })
                                            .await;
                                        current_idx = FREE_BUFFERS.receive().await;
                                        current_fill = 0;
                                    }
                                }

                                draw_dynamic_ui(&mut display, &ui)
                                    .expect("failed to redraw recording UI");
                            }

                            if stop_requested {
                                break;
                            }

                            Timer::after(Duration::from_millis(2)).await;
                        }

                        if current_fill > 0 {
                            FILLED_BUFFERS
                                .send(WriterMsg::Data {
                                    buffer_idx: current_idx,
                                    sample_len: current_fill,
                                })
                                .await;
                        } else {
                            FREE_BUFFERS.send(current_idx).await;
                        }

                        FILLED_BUFFERS.send(WriterMsg::Finish).await;
                        ui.set_saving();
                        ui_dirty = true;
                        info!(
                            "recording finished, saving to SD after {} samples",
                            ui.samples_recorded
                        );
                    }
                    UiMode::Recording => {
                        ui.stats_line.clear();
                        let _ = ui.stats_line.push_str("Stopping...");
                        ui_dirty = true;
                    }
                    UiMode::Saving => {}
                },
                _ => {}
            }
        }

        match ui.mode {
            UiMode::Idle | UiMode::Done => {
                if ui_dirty {
                    draw_dynamic_ui(&mut display, &ui).expect("failed to redraw idle/done UI");
                    ui_dirty = false;
                }
                Timer::after(Duration::from_millis(15)).await;
            }
            UiMode::Recording => Timer::after(Duration::from_millis(15)).await,
            UiMode::Saving => {
                if let Some(stats) = SAVE_DONE.try_take() {
                    ui.set_done(stats);
                    let data_size = format_bytes_short(stats.data_bytes);
                    info!(
                        "saved {} in {} ms using {} chunks",
                        data_size,
                        stats.elapsed_ms,
                        stats.chunks
                    );
                    ui_dirty = true;
                }

                if ui_dirty {
                    draw_dynamic_ui(&mut display, &ui).expect("failed to redraw saving UI");
                    ui_dirty = false;
                }
                Timer::after(Duration::from_millis(15)).await;
            }
        }
    }
}

#[embassy_executor::task]
async fn writer_task(volume_mgr: SdVolumeManager<'static>) {
    loop {
        let request = START_RECORD.wait().await;
        let started = Instant::now();

        let volume = volume_mgr
            .open_volume(VolumeIdx(0))
            .expect("failed to open SD volume 0 in writer");
        let root_dir = volume
            .open_root_dir()
            .expect("failed to open SD root directory in writer");
        write_next_sequence(&root_dir, request.next_sequence);
        let wav_file = root_dir
            .open_file_in_dir(
                request.file_name.as_str(),
                FileMode::ReadWriteCreateOrTruncate,
            )
            .expect("failed to open stream WAV file");

        let placeholder = wav_header_pcm_mono_16bit(SAMPLE_RATE_HZ, 0);
        wav_file
            .write(&placeholder)
            .expect("failed to write stream WAV header");

        let mut total_samples = 0usize;
        let mut chunks = 0usize;
        let mut stage = [0u8; WRITE_STAGE_BYTES];

        loop {
            match FILLED_BUFFERS.receive().await {
                WriterMsg::Data {
                    buffer_idx,
                    sample_len,
                } => {
                    let samples = buffer(buffer_idx);
                    for chunk in samples[..sample_len].chunks(WRITE_STAGE_BYTES / 2) {
                        for (sample, bytes) in chunk.iter().zip(stage.chunks_exact_mut(2)) {
                            bytes.copy_from_slice(&sample.to_le_bytes());
                        }
                        wav_file
                            .write(&stage[..chunk.len() * 2])
                            .expect("failed to write stream WAV chunk");
                    }

                    total_samples += sample_len;
                    chunks += 1;
                    FREE_BUFFERS.send(buffer_idx).await;
                }
                WriterMsg::Finish => {
                    let data_bytes = (total_samples * 2) as u32;
                    let final_header = wav_header_pcm_mono_16bit(SAMPLE_RATE_HZ, data_bytes);
                    wav_file
                        .seek_from_start(0)
                        .expect("failed to seek stream WAV header");
                    wav_file
                        .write(&final_header)
                        .expect("failed to rewrite stream WAV header");
                    wav_file.flush().expect("failed to flush stream WAV file");

                    SAVE_DONE.signal(SaveStats {
                        data_bytes,
                        elapsed_ms: started.elapsed().as_millis(),
                        chunks,
                    });
                    break;
                }
            }
        }
    }
}

fn prepare_session_channels() {
    FREE_BUFFERS.clear();
    FILLED_BUFFERS.clear();
    START_RECORD.reset();
    SAVE_DONE.reset();
    FREE_BUFFERS.try_send(0).ok();
    FREE_BUFFERS.try_send(1).ok();
}

fn read_current_sequence(volume_mgr: &SdVolumeManager<'static>) -> u32 {
    let volume = volume_mgr
        .open_volume(VolumeIdx(0))
        .expect("failed to open SD volume 0");
    let root_dir = volume
        .open_root_dir()
        .expect("failed to open SD root directory");
    read_next_sequence(&root_dir)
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

fn format_bytes_short(bytes: u32) -> String<16> {
    let mut text = String::<16>::new();

    if bytes < 1024 {
        let _ = write!(text, "{} B", bytes);
    } else if bytes < 1024 * 1024 {
        let whole = bytes / 1024;
        let frac = ((bytes % 1024) * 10) / 1024;
        let _ = write!(text, "{}.{} KiB", whole, frac);
    } else {
        let whole = bytes / (1024 * 1024);
        let frac = ((bytes % (1024 * 1024)) * 10) / (1024 * 1024);
        let _ = write!(text, "{}.{} MiB", whole, frac);
    }

    text
}

fn buffer_mut(idx: u8) -> &'static mut [i16; BUFFER_SAMPLES] {
    let base = core::ptr::addr_of_mut!(AUDIO_BUFFERS) as *mut [i16; BUFFER_SAMPLES];
    unsafe { &mut *base.add(idx as usize) }
}

fn buffer(idx: u8) -> &'static [i16; BUFFER_SAMPLES] {
    let base = core::ptr::addr_of!(AUDIO_BUFFERS) as *const [i16; BUFFER_SAMPLES];
    unsafe { &*base.add(idx as usize) }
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

    Text::new("Stream Record", Point::new(24, 28), title_style).draw(display)?;
    Line::new(Point::new(18, 58), Point::new(220, 58))
        .into_styled(PrimitiveStyle::with_stroke(Rgb565::MAGENTA, 1))
        .draw(display)?;
    Text::new("Enter toggles recording", Point::new(24, 102), body_style).draw(display)?;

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

    Text::new(&ui.file_name, Point::new(24, 42), body_style).draw(display)?;

    let mut line = String::<48>::new();
    let _ = write!(
        line,
        "{} {}.{}s peak:{}",
        mode_label(ui.mode),
        ui.elapsed_tenths() / 10,
        ui.elapsed_tenths() % 10,
        ui.peak_abs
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

fn mode_label(mode: UiMode) -> &'static str {
    match mode {
        UiMode::Idle => "idle",
        UiMode::Recording => "rec",
        UiMode::Saving => "save",
        UiMode::Done => "done",
    }
}
