#![no_std]
#![no_main]

use core::fmt::Write;

use cardputer_rs::{
    audio::parse_wav_header,
    board::Board,
    init_logging,
    sdcard::{SdSpiDevice, new_volume_manager, prepare_sdcard},
};
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use embedded_sdmmc::{Mode as FileMode, VolumeIdx};
use esp_backtrace as _;
use esp_hal::delay::Delay;
use heapless::String;
use log::info;

const TARGET_FILE: &str = "REC0052.WAV";
const HEADER_BYTES: usize = 4096;
const SAMPLE_PROBE_BYTES: usize = 64;

esp_bootloader_esp_idf::esp_app_desc!();

#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    init_logging();
    let _spawner = spawner;

    let Board { sd, .. } = Board::init();
    let cardputer_rs::board::SdParts {
        spi: sd_spi,
        cs: sd_cs,
    } = sd;

    let sd_device =
        SdSpiDevice::new(sd_spi, sd_cs, Delay::new()).expect("failed to build SD SPI device");
    let sdcard = embedded_sdmmc::SdCard::new(sd_device, Delay::new());
    prepare_sdcard(&sdcard).expect("failed to initialize SD card");
    let volume_mgr = new_volume_manager(sdcard);
    let volume = volume_mgr
        .open_volume(VolumeIdx(0))
        .expect("failed to open SD volume 0");
    let raw_volume = volume.to_raw_volume();
    let root_dir = volume_mgr
        .open_root_dir(raw_volume)
        .expect("failed to open SD root directory");

    let file = volume_mgr
        .open_file_in_dir(root_dir, TARGET_FILE, FileMode::ReadOnly)
        .expect("failed to open target WAV")
        .to_file(&volume_mgr);

    let mut header_buf = [0u8; HEADER_BYTES];
    let header_len = file.read(&mut header_buf).unwrap_or(0);
    info!(
        "inspect target: name={} header_probe={} size={}",
        TARGET_FILE,
        header_len,
        file.length()
    );
    info!(
        "inspect target header hex: {}",
        hex_bytes(&header_buf[..header_len.min(64)])
    );

    match parse_wav_header(&header_buf[..header_len]) {
        Ok(format) => {
            info!(
                "inspect target format: fmt={} ch={} rate={} byte_rate={} align={} bits={} data_offset={} data_bytes={}",
                format.audio_format,
                format.channels,
                format.sample_rate_hz,
                format.byte_rate,
                format.block_align,
                format.bits_per_sample,
                format.data_offset,
                format.data_bytes
            );

            file.seek_from_start(format.data_offset)
                .expect("failed to seek to data");
            let mut sample_buf = [0u8; SAMPLE_PROBE_BYTES];
            let read_len = file.read(&mut sample_buf).unwrap_or(0);
            info!(
                "inspect target data probe: read={} data_hex={}",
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
                let _ = write!(line, "inspect target pcm:");
                for frame_idx in 0..dump_frames {
                    let _ = write!(line, " [");
                    for ch in 0..format.channels as usize {
                        let sample_idx = (frame_idx * format.channels as usize + ch) * 2;
                        let sample = i16::from_le_bytes([
                            sample_buf[sample_idx],
                            sample_buf[sample_idx + 1],
                        ]);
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
        Err(err) => {
            info!("inspect target parse error: {:?}", err);
        }
    }

    loop {
        Timer::after(Duration::from_secs(1)).await;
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
