use esp_hal::{
    clock::CpuClock,
    gpio::{Level, Output, OutputConfig},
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
}

pub struct Board {
    pub backlight: Output<'static>,
}

impl Board {
    pub fn init() -> Self {
        let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
        let peripherals = esp_hal::init(config);

        let timg0 = TimerGroup::new(peripherals.TIMG0);
        esp_rtos::start(timg0.timer0);

        let backlight = Output::new(
            peripherals.GPIO38,
            Level::High,
            OutputConfig::default(),
        );

        Self { backlight }
    }
}
