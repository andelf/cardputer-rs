use display_interface_spi::SPIInterface;
use embedded_hal::{
    delay::DelayNs,
    digital::OutputPin,
    spi::SpiBus,
};
use embedded_hal_bus::spi::ExclusiveDevice;
use mipidsi08::{
    Builder, Display,
    error::InitError,
    models::ST7789,
    options::{ColorInversion, Orientation, Rotation},
};

pub const LCD_WIDTH: u16 = 135;
pub const LCD_HEIGHT: u16 = 240;
pub const LCD_OFFSET_X: u16 = 52;
pub const LCD_OFFSET_Y: u16 = 40;

pub type CardputerDisplay<SPI, DC, CS, RST> =
    Display<SPIInterface<ExclusiveDevice<SPI, CS, embedded_hal_bus::spi::NoDelay>, DC>, ST7789, RST>;

pub fn build_cardputer_display<SPI, DC, CS, RST, DELAY>(
    spi: SPI,
    dc: DC,
    cs: CS,
    rst: RST,
    _buffer: &mut [u8],
    delay: &mut DELAY,
) -> Result<CardputerDisplay<SPI, DC, CS, RST>, InitError<RST::Error>>
where
    SPI: SpiBus<u8>,
    DC: OutputPin,
    CS: OutputPin,
    RST: OutputPin,
    DELAY: DelayNs,
{
    let spi_device =
        ExclusiveDevice::new_no_delay(spi, cs).expect("failed to build exclusive SPI device");
    let di = SPIInterface::new(spi_device, dc);

    Builder::new(ST7789, di)
        .display_size(LCD_WIDTH, LCD_HEIGHT)
        .display_offset(LCD_OFFSET_X, LCD_OFFSET_Y)
        .orientation(Orientation::new().rotate(Rotation::Deg90))
        .invert_colors(ColorInversion::Inverted)
        .reset_pin(rst)
        .init(delay)
}
