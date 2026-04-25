#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

use cardputer_rs::{
    board::pins,
    init_logging,
    sdcard::{SdFatCard, new_volume_manager, prepare_sdcard, sd_spi_config},
};
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use embedded_sdmmc::VolumeIdx;
use esp_backtrace as _;
use esp_hal::{
    Blocking,
    clock::CpuClock,
    delay::Delay,
    gpio::{Level, Output, OutputConfig},
    interrupt::software::SoftwareInterruptControl,
    spi::master::Spi,
    timer::timg::TimerGroup,
};
use log::{error, info};

// Required by the esp-idf bootloader image format.
esp_bootloader_esp_idf::esp_app_desc!();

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
    let sw_int = SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    esp_rtos::start(timg0.timer0, sw_int.software_interrupt0);

    let _spawner = spawner;

    let spi: Spi<'_, Blocking> = Spi::new(peripherals.SPI2, sd_spi_config())
        .expect("failed to create SPI2")
        .with_sck(peripherals.GPIO40)
        .with_mosi(peripherals.GPIO14)
        .with_miso(peripherals.GPIO39);

    let sd_cs = Output::new(peripherals.GPIO12, Level::High, OutputConfig::default());
    let spi_device = cardputer_rs::sdcard::SdSpiDevice::new(spi, sd_cs, Delay::new())
        .expect("failed to build exclusive SPI device for SD");
    let sdcard: SdFatCard<'_> = embedded_sdmmc::SdCard::new(spi_device, Delay::new());

    info!(
        "starting SD info on SPI pins cs={} mosi={} miso={} clk={}",
        pins::SD_CS,
        pins::SD_MOSI,
        pins::SD_MISO,
        pins::SD_CLK
    );

    let card_size = match prepare_sdcard(&sdcard) {
        Ok(bytes) => bytes,
        Err(err) => {
            error!("failed to talk to SD card: {:?}", err);
            loop {
                Timer::after(Duration::from_secs(1)).await;
            }
        }
    };

    let volume_mgr = new_volume_manager(sdcard);
    print_info(&volume_mgr, card_size);

    loop {
        Timer::after(Duration::from_secs(1)).await;
    }
}

fn print_info(volume_mgr: &cardputer_rs::sdcard::SdVolumeManager<'_>, card_size: u64) {
    info!(
        "SD capacity: {} bytes ({:.2} GiB)",
        card_size,
        bytes_to_gib(card_size)
    );

    let volume = match volume_mgr.open_volume(VolumeIdx(0)) {
        Ok(volume) => volume,
        Err(err) => {
            error!("failed to open FAT volume 0: {:?}", err);
            return;
        }
    };
    info!("mounted volume: {:?}", volume);

    let root_dir = match volume.open_root_dir() {
        Ok(root_dir) => root_dir,
        Err(err) => {
            error!("failed to open root directory: {:?}", err);
            return;
        }
    };

    let mut file_count = 0usize;
    let mut dir_count = 0usize;
    let mut total_file_bytes = 0u64;

    esp_println::println!("Root directory:");
    if let Err(err) = root_dir.iterate_dir(|entry| {
        if entry.attributes.is_directory() {
            dir_count += 1;
        } else {
            file_count += 1;
            total_file_bytes += u64::from(entry.size);
        }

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

    info!(
        "root summary: {} file(s), {} dir(s), {} byte(s) in files",
        file_count, dir_count, total_file_bytes
    );
}

fn bytes_to_gib(bytes: u64) -> f32 {
    bytes as f32 / (1024.0 * 1024.0 * 1024.0)
}
