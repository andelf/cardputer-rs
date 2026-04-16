#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

use cardputer_rs::{
    board::pins,
    init_logging,
    sdcard::{FixedTimeSource, sd_spi_config},
};
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use embedded_sdmmc::{Mode as FileMode, SdCard, VolumeIdx, VolumeManager};
use esp_backtrace as _;
use esp_hal::{
    Blocking,
    clock::CpuClock,
    delay::Delay,
    gpio::{Level, Output, OutputConfig},
    spi::master::Spi,
    timer::timg::TimerGroup,
};
use log::{error, info};

// Required by the esp-idf bootloader image format.
esp_bootloader_esp_idf::esp_app_desc!();

type SdSpiDevice<'a> = embedded_hal_bus::spi::ExclusiveDevice<Spi<'a, Blocking>, Output<'a>, Delay>;
type SdVolumeManager<'a> = VolumeManager<SdCard<SdSpiDevice<'a>, Delay>, FixedTimeSource, 4, 4, 1>;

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

    let spi: Spi<'_, Blocking> = Spi::new(peripherals.SPI2, sd_spi_config())
        .expect("failed to create SPI2")
        .with_sck(peripherals.GPIO40)
        .with_mosi(peripherals.GPIO14)
        .with_miso(peripherals.GPIO39);

    let sd_cs = Output::new(peripherals.GPIO12, Level::High, OutputConfig::default());
    let delay = Delay::new();
    let spi_device = embedded_hal_bus::spi::ExclusiveDevice::new(spi, sd_cs, delay)
        .expect("failed to build exclusive SPI device for SD");

    let sdcard = SdCard::new(spi_device, Delay::new());

    info!(
        "starting SD FAT32 demo on SPI pins cs={} mosi={} miso={} clk={}",
        pins::SD_CS,
        pins::SD_MOSI,
        pins::SD_MISO,
        pins::SD_CLK
    );

    let card_size = match sdcard.num_bytes() {
        Ok(bytes) => bytes,
        Err(err) => {
            error!("failed to talk to SD card: {:?}", err);
            loop {
                Timer::after(Duration::from_secs(1)).await;
            }
        }
    };

    info!("SD card detected, size={} bytes", card_size);

    let volume_mgr: SdVolumeManager<'_> =
        VolumeManager::new_with_limits(sdcard, FixedTimeSource, 0xAA00_0000);

    run_demo(&volume_mgr);

    loop {
        Timer::after(Duration::from_secs(1)).await;
    }
}

fn run_demo(volume_mgr: &SdVolumeManager<'_>) {
    let volume = match volume_mgr.open_volume(VolumeIdx(0)) {
        Ok(volume) => volume,
        Err(err) => {
            error!("failed to open FAT volume 0: {:?}", err);
            return;
        }
    };
    info!("mounted volume 0: {:?}", volume);

    let root_dir = match volume.open_root_dir() {
        Ok(root_dir) => root_dir,
        Err(err) => {
            error!("failed to open root directory: {:?}", err);
            return;
        }
    };
    info!("root directory:");
    if let Err(err) = root_dir.iterate_dir(|entry| {
        esp_println::println!(
            "{:12} {:9} {} {}",
            entry.name,
            entry.size,
            entry.mtime,
            if entry.attributes.is_directory() {
                "<DIR>"
            } else {
                ""
            }
        );
    }) {
        error!("failed to list root directory: {:?}", err);
        return;
    }

    let log_name = "LOGFILE.TXT";
    let delete_name = "DELETE.TXT";

    let log_file = match root_dir.open_file_in_dir(log_name, FileMode::ReadWriteCreateOrAppend) {
        Ok(file) => file,
        Err(err) => {
            error!("failed to open {}: {:?}", log_name, err);
            return;
        }
    };
    if let Err(err) = log_file.write(b"cardputer-rs SD FAT32 demo\r\n") {
        error!("failed to write {}: {:?}", log_name, err);
        return;
    }
    if let Err(err) = log_file.write(b"append log line\r\n") {
        error!("failed to append {}: {:?}", log_name, err);
        return;
    }
    if let Err(err) = log_file.flush() {
        error!("failed to flush {}: {:?}", log_name, err);
        return;
    }
    info!("updated {}", log_name);

    let delete_file = match root_dir.open_file_in_dir(delete_name, FileMode::ReadWriteCreateOrTruncate) {
        Ok(file) => file,
        Err(err) => {
            error!("failed to create {}: {:?}", delete_name, err);
            return;
        }
    };
    if let Err(err) = delete_file.write(b"temporary file\r\n") {
        error!("failed to write {}: {:?}", delete_name, err);
        return;
    }
    if let Err(err) = delete_file.flush() {
        error!("failed to flush {}: {:?}", delete_name, err);
        return;
    }
    drop(delete_file);

    match root_dir.delete_file_in_dir(delete_name) {
        Ok(()) => info!("deleted {}", delete_name),
        Err(err) => {
            error!("failed to delete {}: {:?}", delete_name, err);
            return;
        }
    }

    info!("directory after create/append/delete:");
    if let Err(err) = root_dir.iterate_dir(|entry| {
        esp_println::println!(
            "{:12} {:9} {} {}",
            entry.name,
            entry.size,
            entry.mtime,
            if entry.attributes.is_directory() {
                "<DIR>"
            } else {
                ""
            }
        );
    }) {
        error!("failed to list final root directory: {:?}", err);
        return;
    }

    info!("SD FAT32 demo complete");
}
