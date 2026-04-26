use embedded_hal_bus::spi::ExclusiveDevice;
use embedded_sdmmc::VolumeManager;
use embedded_sdmmc::{RawDirectory, SdCard, TimeSource, Timestamp, VolumeIdx};
use esp_hal::{
    Blocking,
    delay::Delay,
    gpio::Output,
    spi::{
        Mode,
        master::{Config as SpiConfig, ConfigError as SpiConfigError, Spi},
    },
    time::Rate,
};
use log::warn;

pub const DEFAULT_TIMESTAMP: Timestamp = Timestamp {
    year_since_1970: 56,
    zero_indexed_month: 3,
    zero_indexed_day: 16,
    hours: 0,
    minutes: 0,
    seconds: 0,
};

pub const MAX_OPEN_DIRS: usize = 4;
pub const MAX_OPEN_FILES: usize = 4;
pub const MAX_OPEN_VOLUMES: usize = 1;
pub const VOLUME_ID_OFFSET: u32 = 0xAA00_0000;
pub const SD_SPI_INIT_KHZ: u32 = 400;
pub const SD_SPI_DATA_MHZ: u32 = 20;

pub type SdSpiDevice<'a> = ExclusiveDevice<Spi<'a, Blocking>, Output<'a>, Delay>;
pub type SdFatCard<'a> = SdCard<SdSpiDevice<'a>, Delay>;
pub type SdDirectory<'a> = embedded_sdmmc::Directory<
    'a,
    SdFatCard<'a>,
    FixedTimeSource,
    MAX_OPEN_DIRS,
    MAX_OPEN_FILES,
    MAX_OPEN_VOLUMES,
>;
pub type SdFile<'a> = embedded_sdmmc::File<
    'a,
    SdFatCard<'a>,
    FixedTimeSource,
    MAX_OPEN_DIRS,
    MAX_OPEN_FILES,
    MAX_OPEN_VOLUMES,
>;
pub type SdVolumeManager<'a> =
    VolumeManager<SdFatCard<'a>, FixedTimeSource, MAX_OPEN_DIRS, MAX_OPEN_FILES, MAX_OPEN_VOLUMES>;
pub type SdVolume<'a> = embedded_sdmmc::Volume<
    'a,
    SdFatCard<'a>,
    FixedTimeSource,
    MAX_OPEN_DIRS,
    MAX_OPEN_FILES,
    MAX_OPEN_VOLUMES,
>;

#[derive(Clone, Copy, Debug, Default)]
pub struct FixedTimeSource;

impl TimeSource for FixedTimeSource {
    fn get_timestamp(&self) -> Timestamp {
        DEFAULT_TIMESTAMP
    }
}

pub fn sd_spi_config() -> SpiConfig {
    SpiConfig::default()
        .with_frequency(Rate::from_khz(SD_SPI_INIT_KHZ))
        .with_mode(Mode::_0)
}

pub fn sd_data_spi_config() -> SpiConfig {
    SpiConfig::default()
        .with_frequency(Rate::from_mhz(SD_SPI_DATA_MHZ))
        .with_mode(Mode::_0)
}

pub fn new_sdcard<'a>(spi: Spi<'a, Blocking>, cs: Output<'a>) -> SdFatCard<'a> {
    let sd_device = SdSpiDevice::new(spi, cs, Delay::new())
        .expect("failed to build exclusive SPI device for SD");
    SdCard::new(sd_device, Delay::new())
}

pub fn switch_sdcard_to_data_rate(sdcard: &SdFatCard<'_>) -> Result<(), SpiConfigError> {
    sdcard.spi(|spi_device| spi_device.bus_mut().apply_config(&sd_data_spi_config()))
}

pub fn prepare_sdcard(sdcard: &SdFatCard<'_>) -> Result<u64, embedded_sdmmc::sdcard::Error> {
    let bytes = sdcard.num_bytes()?;
    if let Err(err) = switch_sdcard_to_data_rate(sdcard) {
        warn!(
            "sd data-rate switch failed, staying at init frequency: {:?}",
            err
        );
    }
    Ok(bytes)
}

pub fn new_volume_manager<'a>(sdcard: SdFatCard<'a>) -> SdVolumeManager<'a> {
    VolumeManager::new_with_limits(sdcard, FixedTimeSource, VOLUME_ID_OFFSET)
}

pub fn open_volume0<'a>(volume_mgr: &'a SdVolumeManager<'a>) -> SdVolume<'a> {
    volume_mgr
        .open_volume(VolumeIdx(0))
        .expect("failed to open SD volume 0")
}

/// Opens the root directory of volume 0 as a raw handle.
///
/// # Safety
///
/// This helper intentionally converts a droppable [`SdVolume`] into a
/// [`embedded_sdmmc::RawVolume`] through `Volume::to_raw_volume(self)`.
/// That conversion consumes the safe `Volume` wrapper and prevents its `Drop`
/// path from running. The caller therefore owns the full lifetime management
/// of every raw handle created from this point onward.
///
/// Required caller invariants:
///
/// - Close the returned [`RawDirectory`] with `VolumeManager::close_dir`.
/// - Close the corresponding raw volume with `VolumeManager::close_volume`.
/// - Do not open volume 0 again until both raw handles are closed.
/// - Keep the raw handle usage scoped and balanced in one control path.
///
/// This project is built with `MAX_OPEN_VOLUMES = 1`, so leaking the raw
/// volume behind this helper will quickly trigger `TooManyOpenVolumes`.
/// Prefer explicit `open_volume0(...).to_raw_volume()` plus manual
/// `open_root_dir` / `close_dir` / `close_volume` in new code.
pub unsafe fn open_raw_root_dir0<'a>(volume_mgr: &'a SdVolumeManager<'a>) -> RawDirectory {
    let volume = open_volume0(volume_mgr);
    let raw_volume = volume.to_raw_volume();
    volume_mgr
        .open_root_dir(raw_volume)
        .expect("failed to open SD root directory")
}
