use crate::sdcard::sd_spi_config;
use esp_hal::{
    Blocking,
    clock::CpuClock,
    delay::Delay,
    gpio::{Level, Output, OutputConfig},
    i2c::master::{Config as I2cConfig, I2c},
    interrupt::software::SoftwareInterruptControl,
    peripherals,
    spi::{
        Mode,
        master::{Config as SpiConfig, Spi},
    },
    time::Rate,
    timer::timg::TimerGroup,
};

pub mod pins {
    pub const LCD_BACKLIGHT: u8 = 38;
    pub const LCD_RESET: u8 = 33;
    pub const LCD_RS: u8 = 34;
    pub const LCD_MOSI: u8 = 35;
    pub const LCD_SCK: u8 = 36;
    pub const LCD_CS: u8 = 37;

    pub const I2C_SDA: u8 = 8;
    pub const I2C_SCL: u8 = 9;
    pub const KEYBOARD_INT: u8 = 11;
    pub const AUDIO_BCLK: u8 = 41;
    pub const AUDIO_LRCK: u8 = 43;
    pub const AUDIO_TO_CODEC: u8 = 42;
    pub const AUDIO_FROM_CODEC: u8 = 46;

    pub const BATTERY_ADC: u8 = 10;
    pub const IR_TX: u8 = 44;

    pub const SD_CS: u8 = 12;
    pub const SD_MOSI: u8 = 14;
    pub const SD_MISO: u8 = 39;
    pub const SD_CLK: u8 = 40;

    pub const GPS_TX: u8 = 13;
    pub const GPS_RX: u8 = 15;
    pub const LORA_NSS: u8 = 5;
}

pub type BoardI2c = I2c<'static, Blocking>;
pub type BoardSpi = Spi<'static, Blocking>;

pub struct DisplayParts {
    pub backlight: Output<'static>,
    pub rst: Output<'static>,
    pub dc: Output<'static>,
    pub cs: Output<'static>,
    pub spi: BoardSpi,
}

pub struct SdParts {
    pub spi: BoardSpi,
    pub cs: Output<'static>,
}

pub struct AudioParts {
    pub i2s0: peripherals::I2S0<'static>,
    pub i2s1: peripherals::I2S1<'static>,
    pub dma_ch0: peripherals::DMA_CH0<'static>,
    pub dma_ch1: peripherals::DMA_CH1<'static>,
    pub bclk: peripherals::GPIO41<'static>,
    pub ws: peripherals::GPIO43<'static>,
    pub to_codec: peripherals::GPIO42<'static>,
    pub from_codec: peripherals::GPIO46<'static>,
}

pub struct Board {
    pub delay: Delay,
    pub display: DisplayParts,
    pub lora_nss: Output<'static>,
    pub adc1: peripherals::ADC1<'static>,
    pub battery_adc: peripherals::GPIO10<'static>,
    pub bt: peripherals::BT<'static>,
    pub flash: peripherals::FLASH<'static>,
    pub i2c: BoardI2c,
    pub sd: SdParts,
    pub audio: AudioParts,
    pub keyboard_int: peripherals::GPIO11<'static>,
}

impl Board {
    pub fn init() -> Self {
        let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
        let peripherals = esp_hal::init(config);

        let timg0 = TimerGroup::new(peripherals.TIMG0);
        let sw_int = SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
        esp_rtos::start(timg0.timer0, sw_int.software_interrupt0);

        let display = DisplayParts {
            backlight: Output::new(peripherals.GPIO38, Level::High, OutputConfig::default()),
            rst: Output::new(peripherals.GPIO33, Level::High, OutputConfig::default()),
            dc: Output::new(peripherals.GPIO34, Level::Low, OutputConfig::default()),
            cs: Output::new(peripherals.GPIO37, Level::Low, OutputConfig::default()),
            spi: Spi::new(
                peripherals.SPI3,
                SpiConfig::default()
                    .with_frequency(Rate::from_mhz(40))
                    .with_mode(Mode::_0),
            )
            .expect("failed to create SPI3")
            .with_sck(peripherals.GPIO36)
            .with_mosi(peripherals.GPIO35),
        };

        let i2c = I2c::new(
            peripherals.I2C0,
            I2cConfig::default().with_frequency(Rate::from_khz(100)),
        )
        .expect("failed to create I2C0")
        .with_sda(peripherals.GPIO8)
        .with_scl(peripherals.GPIO9);

        let sd = SdParts {
            spi: Spi::new(peripherals.SPI2, sd_spi_config())
                .expect("failed to create SPI2")
                .with_sck(peripherals.GPIO40)
                .with_mosi(peripherals.GPIO14)
                .with_miso(peripherals.GPIO39),
            cs: Output::new(peripherals.GPIO12, Level::High, OutputConfig::default()),
        };

        let audio = AudioParts {
            i2s0: peripherals.I2S0,
            i2s1: peripherals.I2S1,
            dma_ch0: peripherals.DMA_CH0,
            dma_ch1: peripherals.DMA_CH1,
            bclk: peripherals.GPIO41,
            ws: peripherals.GPIO43,
            to_codec: peripherals.GPIO42,
            from_codec: peripherals.GPIO46,
        };

        Self {
            delay: Delay::new(),
            display,
            lora_nss: Output::new(peripherals.GPIO5, Level::High, OutputConfig::default()),
            adc1: peripherals.ADC1,
            battery_adc: peripherals.GPIO10,
            bt: peripherals.BT,
            flash: peripherals.FLASH,
            i2c,
            sd,
            audio,
            keyboard_int: peripherals.GPIO11,
        }
    }
}
