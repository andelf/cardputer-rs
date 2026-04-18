use embedded_hal_bus::spi::ExclusiveDevice;
use embedded_sdmmc::VolumeManager;
use embedded_sdmmc::{RawDirectory, SdCard, TimeSource, Timestamp, VolumeIdx};
use esp_hal::{
    Blocking,
    delay::Delay,
    gpio::Output,
    spi::{
        Mode,
        master::{Config as SpiConfig, Spi},
    },
    time::Rate,
};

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
pub type SdVolume<'a> =
    embedded_sdmmc::Volume<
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
        .with_frequency(Rate::from_mhz(25))
        .with_mode(Mode::_0)
}

pub fn new_sdcard<'a>(spi: Spi<'a, Blocking>, cs: Output<'a>) -> SdFatCard<'a> {
    let sd_device =
        SdSpiDevice::new(spi, cs, Delay::new()).expect("failed to build exclusive SPI device for SD");
    SdCard::new(sd_device, Delay::new())
}

pub fn new_volume_manager<'a>(sdcard: SdFatCard<'a>) -> SdVolumeManager<'a> {
    VolumeManager::new_with_limits(sdcard, FixedTimeSource, VOLUME_ID_OFFSET)
}

pub fn open_volume0<'a>(volume_mgr: &'a SdVolumeManager<'a>) -> SdVolume<'a> {
    volume_mgr
        .open_volume(VolumeIdx(0))
        .expect("failed to open SD volume 0")
}

pub fn open_raw_root_dir0<'a>(volume_mgr: &'a SdVolumeManager<'a>) -> RawDirectory {
    let volume = open_volume0(volume_mgr);
    let raw_volume = volume.to_raw_volume();
    volume_mgr
        .open_root_dir(raw_volume)
        .expect("failed to open SD root directory")
}
