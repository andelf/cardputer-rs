#![no_std]
#![no_main]

use core::fmt::Write;

use cardputer_rs::{
    audio::{WavFormat, WavParseError, parse_wav_header},
    board::Board,
    display::build_cardputer_display,
    init_logging,
    keyboard::{Key, SpecialKey, Tca8418Keyboard},
    recording::format_bytes_short,
    sdcard::{SdSpiDevice, SdVolumeManager, new_volume_manager},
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
use esp_hal::{delay::Delay, time::Rate};
use heapless::{String, Vec};
use log::info;

const MAX_WAV_FILES: usize = 64;
const HEADER_BYTES: usize = 4096;
const SAMPLE_PROBE_BYTES: usize = 64;

esp_bootloader_esp_idf::esp_app_desc!();

#[derive(Clone)]
struct WavFileEntry {
    name: String<12>,
    size: u32,
}

struct UiState {
    selected: usize,
    files: Vec<WavFileEntry, MAX_WAV_FILES>,
    title: String<24>,
    info: String<64>,
    footer: String<48>,
    overflow: usize,
}

impl UiState {
    fn new() -> Self {
        Self {
            selected: 0,
            files: Vec::new(),
            title: String::new(),
            info: String::new(),
            footer: String::new(),
            overflow: 0,
        }
    }

    fn selected_file(&self) -> Option<&WavFileEntry> {
        self.files.get(self.selected)
    }
}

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
        .expect("failed to init display");

    let mut keyboard = Tca8418Keyboard::new(i2c);
    keyboard.init().expect("failed to init keyboard");
    drain_keyboard(&mut keyboard);

    let sd_device =
        SdSpiDevice::new(sd_spi, sd_cs, Delay::new()).expect("failed to build SD SPI device");
    let sdcard = embedded_sdmmc::SdCard::new(sd_device, Delay::new());
    let volume_mgr = new_volume_manager(sdcard);
    let volume = volume_mgr
        .open_volume(VolumeIdx(0))
        .expect("failed to open SD volume 0");
    let raw_volume = volume.to_raw_volume();
    let root_dir = volume_mgr
        .open_root_dir(raw_volume)
        .expect("failed to open SD root directory");

    let mut ui = UiState::new();
    scan_wav_files(&volume_mgr, root_dir, &mut ui);
    let mut header_buf = [0u8; HEADER_BYTES];
    refresh_selection_info(&volume_mgr, root_dir, &mut ui, &mut header_buf);
    draw_ui(&mut display, &ui).expect("failed to draw WAV inspect UI");

    loop {
        while let Some(event) = keyboard.poll_event().expect("keyboard poll failed") {
            if !event.pressed {
                continue;
            }

            match event.key {
                Key::Special(SpecialKey::Tab) if !ui.files.is_empty() => {
                    ui.selected = (ui.selected + 1) % ui.files.len();
                    refresh_selection_info(&volume_mgr, root_dir, &mut ui, &mut header_buf);
                    draw_ui(&mut display, &ui).expect("failed to redraw WAV inspect UI");
                }
                Key::Special(SpecialKey::Backspace) if !ui.files.is_empty() => {
                    ui.selected = if ui.selected == 0 {
                        ui.files.len() - 1
                    } else {
                        ui.selected - 1
                    };
                    refresh_selection_info(&volume_mgr, root_dir, &mut ui, &mut header_buf);
                    draw_ui(&mut display, &ui).expect("failed to redraw WAV inspect UI");
                }
                Key::Special(SpecialKey::Enter) => {
                    if let Some(file_entry) = ui.selected_file().cloned() {
                        inspect_selected_file(
                            &volume_mgr,
                            root_dir,
                            file_entry.name.as_str(),
                            file_entry.size,
                            &mut header_buf,
                        );
                    }
                }
                _ => {}
            }
        }

        Timer::after(Duration::from_millis(20)).await;
    }
}

fn drain_keyboard(keyboard: &mut Tca8418Keyboard<cardputer_rs::board::BoardI2c>) {
    while keyboard
        .poll_event()
        .expect("failed to drain keyboard events")
        .is_some()
    {}
}

fn scan_wav_files(volume_mgr: &SdVolumeManager<'_>, root_dir: RawDirectory, ui: &mut UiState) {
    ui.files.clear();
    ui.overflow = 0;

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
            ui.overflow += 1;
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
        let _ = ui.info.push_str("Root dir has no .WAV");
        let _ = ui.footer.push_str("Copy WAV to SD root");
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

    match inspect_wav_header(volume_mgr, root_dir, file.name.as_str(), header_buf) {
        Ok(format) => {
            let channels = if format.channels == 1 {
                "mono"
            } else {
                "stereo"
            };
            let _ = write!(
                ui.info,
                "{} {} {}-bit {}",
                format.sample_rate_hz, channels, format.bits_per_sample, size
            );
            let _ = ui.footer.push_str("Enter dumps header+samples");
        }
        Err(err) => {
            let _ = write!(ui.info, "{}  {:?}", size, err);
            let _ = ui.footer.push_str("Enter dumps raw header bytes");
        }
    }
}

fn inspect_wav_header(
    volume_mgr: &SdVolumeManager<'_>,
    root_dir: RawDirectory,
    name: &str,
    header_buf: &mut [u8; HEADER_BYTES],
) -> Result<WavFormat, WavParseError> {
    let len = read_prefix(volume_mgr, root_dir, name, header_buf);
    parse_wav_header(&header_buf[..len])
}

fn read_prefix(
    volume_mgr: &SdVolumeManager<'_>,
    root_dir: RawDirectory,
    name: &str,
    buf: &mut [u8],
) -> usize {
    let file = volume_mgr
        .open_file_in_dir(root_dir, name, FileMode::ReadOnly)
        .expect("failed to open WAV file")
        .to_file(volume_mgr);
    file.read(buf).unwrap_or(0)
}

fn inspect_selected_file(
    volume_mgr: &SdVolumeManager<'_>,
    root_dir: RawDirectory,
    file_name: &str,
    file_size: u32,
    header_buf: &mut [u8; HEADER_BYTES],
) {
    let header_len = read_prefix(volume_mgr, root_dir, file_name, header_buf);
    info!(
        "inspect WAV: name={} size={} header_probe={} rate_hint={}Hz",
        file_name,
        file_size,
        header_len,
        Rate::from_hz(48_000).as_hz()
    );
    info!(
        "inspect WAV header hex: {}",
        hex_bytes(&header_buf[..header_len.min(64)])
    );

    match parse_wav_header(&header_buf[..header_len]) {
        Ok(format) => {
            info!(
                "inspect WAV format: fmt={} ch={} rate={} byte_rate={} align={} bits={} data_offset={} data_bytes={}",
                format.audio_format,
                format.channels,
                format.sample_rate_hz,
                format.byte_rate,
                format.block_align,
                format.bits_per_sample,
                format.data_offset,
                format.data_bytes
            );
            dump_pcm_probe(volume_mgr, root_dir, file_name, format);
        }
        Err(err) => {
            info!("inspect WAV parse error: {:?}", err);
        }
    }
}

fn dump_pcm_probe(
    volume_mgr: &SdVolumeManager<'_>,
    root_dir: RawDirectory,
    file_name: &str,
    format: WavFormat,
) {
    let file = volume_mgr
        .open_file_in_dir(root_dir, file_name, FileMode::ReadOnly)
        .expect("failed to reopen WAV file")
        .to_file(volume_mgr);
    file.seek_from_start(format.data_offset)
        .expect("failed to seek to data");

    let mut sample_buf = [0u8; SAMPLE_PROBE_BYTES];
    let read_len = file.read(&mut sample_buf).unwrap_or(0);
    info!(
        "inspect WAV data probe: read={} data_hex={}",
        read_len,
        hex_bytes(&sample_buf[..read_len])
    );

    if format.bits_per_sample == 16 {
        let mut line = String::<192>::new();
        let frames = if format.channels == 0 {
            0
        } else {
            (read_len / 2) / format.channels as usize
        };
        let dump_frames = core::cmp::min(frames, 8);
        let _ = write!(line, "inspect WAV pcm:");
        for frame_idx in 0..dump_frames {
            let _ = write!(line, " [");
            for ch in 0..format.channels as usize {
                let sample_idx = (frame_idx * format.channels as usize + ch) * 2;
                let sample =
                    i16::from_le_bytes([sample_buf[sample_idx], sample_buf[sample_idx + 1]]);
                if ch > 0 {
                    let _ = write!(line, ",");
                }
                let _ = write!(line, "{}", sample);
            }
            let _ = write!(line, "]");
        }
        info!("{}", line);
    }
}

fn hex_bytes(bytes: &[u8]) -> String<192> {
    let mut text = String::<192>::new();
    for (idx, byte) in bytes.iter().enumerate() {
        if idx > 0 {
            let _ = text.push(' ');
        }
        let _ = write!(text, "{:02X}", byte);
    }
    text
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

    Text::new("WAV Inspect", Point::new(24, 30), title_style).draw(display)?;
    Text::new(&ui.title, Point::new(24, 48), body_style).draw(display)?;
    Text::new(&ui.info, Point::new(24, 78), accent_style).draw(display)?;
    Text::new(&ui.footer, Point::new(24, 98), body_style).draw(display)?;

    Ok(())
}
