use embedded_sdmmc::{SdCard, TimeSource, Timestamp};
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
use embedded_hal_bus::spi::ExclusiveDevice;

pub const DEFAULT_TIMESTAMP: Timestamp = Timestamp {
    year_since_1970: 56,
    zero_indexed_month: 3,
    zero_indexed_day: 16,
    hours: 0,
    minutes: 0,
    seconds: 0,
};

pub type SdSpiDevice<'a> = ExclusiveDevice<Spi<'a, Blocking>, Output<'a>, Delay>;
pub type SdFatCard<'a> = SdCard<SdSpiDevice<'a>, Delay>;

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
