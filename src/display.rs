use core::convert::Infallible;

use embedded_graphics::pixelcolor::Rgb565;
use embedded_hal::{
    delay::DelayNs,
    digital::OutputPin,
    spi::{ErrorType as SpiErrorType, SpiBus},
};
use mipidsi::{
    Builder,
    Display,
    dcs::{
        BitsPerPixel,
        ExitIdleMode,
        ExitSleepMode,
        InterfaceExt,
        PixelFormat,
        SetAddressMode,
        SetDisplayOn,
        SetInvertMode,
        SetPixelFormat,
    },
    interface::{Interface, InterfaceKind},
    models::{Model, ModelInitError},
    options::{ColorInversion, Orientation, Rotation},
    ConfigurationError, NoResetPin,
};

pub const LCD_WIDTH: u16 = 135;
pub const LCD_HEIGHT: u16 = 240;
pub const LCD_OFFSET_X: u16 = 52;
pub const LCD_OFFSET_Y: u16 = 40;

pub struct CardputerSt7789;

impl Model for CardputerSt7789 {
    type ColorFormat = Rgb565;
    const FRAMEBUFFER_SIZE: (u16, u16) = (240, 320);
    const RESET_DURATION: u32 = 10_000;

    fn init<DELAY, DI>(
        &mut self,
        di: &mut DI,
        delay: &mut DELAY,
        options: &mipidsi::options::ModelOptions,
    ) -> Result<SetAddressMode, ModelInitError<DI::Error>>
    where
        DELAY: DelayNs,
        DI: Interface,
    {
        if !matches!(
            DI::KIND,
            InterfaceKind::Serial4Line | InterfaceKind::Parallel8Bit | InterfaceKind::Parallel16Bit
        ) {
            return Err(ModelInitError::InvalidConfiguration(
                ConfigurationError::UnsupportedInterface,
            ));
        }

        let madctl = SetAddressMode::from(options);
        let pixel_format =
            PixelFormat::with_all(BitsPerPixel::from_rgb_color::<Self::ColorFormat>());

        delay.delay_us(120_000);

        di.write_raw(0xB7, &[0x35])?;
        di.write_raw(0xB2, &[0x0C, 0x0C, 0x00, 0x33, 0x33])?;
        di.write_raw(0xBB, &[0x28])?;
        di.write_raw(0xC0, &[0x0C])?;
        di.write_raw(0xC2, &[0x01, 0xFF])?;
        di.write_raw(0xC3, &[0x10])?;
        di.write_raw(0xC4, &[0x20])?;
        di.write_raw(0xC6, &[0x0F])?;
        di.write_raw(0xD0, &[0xA4, 0xA1])?;
        di.write_raw(0xB0, &[0x00, 0xC0])?;
        di.write_raw(
            0xE0,
            &[
                0xD0, 0x00, 0x02, 0x07, 0x0A, 0x28, 0x32, 0x44, 0x42, 0x06, 0x0E, 0x12,
                0x14, 0x17,
            ],
        )?;
        di.write_raw(
            0xE1,
            &[
                0xD0, 0x00, 0x02, 0x07, 0x0A, 0x28, 0x31, 0x54, 0x47, 0x0E, 0x1C, 0x17,
                0x1B, 0x1E,
            ],
        )?;

        di.write_command(ExitSleepMode)?;
        delay.delay_us(130_000);

        di.write_command(ExitIdleMode)?;
        di.write_command(SetPixelFormat::new(pixel_format))?;
        di.write_command(madctl)?;
        di.write_command(SetInvertMode::new(options.invert_colors))?;
        di.write_command(SetDisplayOn)?;
        delay.delay_us(120_000);

        Ok(madctl)
    }
}

#[derive(Debug)]
pub enum DisplayInterfaceError<SpiError, PinError> {
    Spi(SpiError),
    Pin(PinError),
}

pub struct Spi4WireInterface<'a, SPI, DC, CS> {
    spi: SPI,
    dc: DC,
    cs: CS,
    buffer: &'a mut [u8],
}

impl<'a, SPI, DC, CS> Spi4WireInterface<'a, SPI, DC, CS>
where
    SPI: SpiBus<u8>,
    DC: OutputPin,
    CS: OutputPin,
{
    pub fn new(spi: SPI, dc: DC, cs: CS, buffer: &'a mut [u8]) -> Result<Self, DC::Error>
    where
        CS::Error: Into<DC::Error>,
    {
        let mut interface = Self { spi, dc, cs, buffer };
        interface.dc.set_high()?;
        interface.cs.set_high().map_err(Into::into)?;
        Ok(interface)
    }

    fn write_command_bytes(
        &mut self,
        command: u8,
        args: &[u8],
    ) -> Result<(), DisplayInterfaceError<<SPI as SpiErrorType>::Error, DC::Error>>
    where
        CS::Error: Into<DC::Error>,
    {
        self.cs.set_low().map_err(Into::into).map_err(DisplayInterfaceError::Pin)?;
        self.dc.set_low().map_err(DisplayInterfaceError::Pin)?;
        self.spi.write(&[command]).map_err(DisplayInterfaceError::Spi)?;

        if !args.is_empty() {
            self.dc.set_high().map_err(DisplayInterfaceError::Pin)?;
            self.spi.write(args).map_err(DisplayInterfaceError::Spi)?;
        }

        self.cs.set_high().map_err(Into::into).map_err(DisplayInterfaceError::Pin)?;
        Ok(())
    }

    fn write_data_parts(
        spi: &mut SPI,
        dc: &mut DC,
        cs: &mut CS,
        data: &[u8],
    ) -> Result<(), DisplayInterfaceError<<SPI as SpiErrorType>::Error, DC::Error>>
    where
        CS::Error: Into<DC::Error>,
    {
        cs.set_low().map_err(Into::into).map_err(DisplayInterfaceError::Pin)?;
        dc.set_high().map_err(DisplayInterfaceError::Pin)?;
        spi.write(data).map_err(DisplayInterfaceError::Spi)?;
        cs.set_high().map_err(Into::into).map_err(DisplayInterfaceError::Pin)?;
        Ok(())
    }

    pub fn release(self) -> (SPI, DC, CS) {
        (self.spi, self.dc, self.cs)
    }
}

impl<SPI, DC, CS> Interface for Spi4WireInterface<'_, SPI, DC, CS>
where
    SPI: SpiBus<u8>,
    DC: OutputPin,
    CS: OutputPin,
    CS::Error: Into<DC::Error>,
{
    type Word = u8;
    type Error = DisplayInterfaceError<<SPI as SpiErrorType>::Error, DC::Error>;

    const KIND: InterfaceKind = InterfaceKind::Serial4Line;

    fn send_command(&mut self, command: u8, args: &[u8]) -> Result<(), Self::Error> {
        self.write_command_bytes(command, args)
    }

    fn send_pixels<const N: usize>(
        &mut self,
        pixels: impl IntoIterator<Item = [Self::Word; N]>,
    ) -> Result<(), Self::Error> {
        let mut arrays = pixels.into_iter();
        assert!(self.buffer.len() >= N);

        let mut done = false;
        while !done {
            let mut used = 0;

            for chunk in self.buffer.chunks_exact_mut(N) {
                if let Some(array) = arrays.next() {
                    chunk.copy_from_slice(&array);
                    used += N;
                } else {
                    done = true;
                    break;
                }
            }

            if used > 0 {
                let data = &self.buffer[..used];
                let (spi, dc, cs) = (&mut self.spi, &mut self.dc, &mut self.cs);
                Self::write_data_parts(spi, dc, cs, data)?;
            }
        }

        Ok(())
    }

    fn send_repeated_pixel<const N: usize>(
        &mut self,
        pixel: [Self::Word; N],
        count: u32,
    ) -> Result<(), Self::Error> {
        let fill_count = core::cmp::min(count, (self.buffer.len() / N) as u32);
        let filled_len = fill_count as usize * N;

        for chunk in self.buffer[..filled_len].chunks_exact_mut(N) {
            chunk.copy_from_slice(&pixel);
        }

        let mut remaining = count;
        while remaining >= fill_count && fill_count != 0 {
            let data = &self.buffer[..filled_len];
            let (spi, dc, cs) = (&mut self.spi, &mut self.dc, &mut self.cs);
            Self::write_data_parts(spi, dc, cs, data)?;
            remaining -= fill_count;
        }

        if remaining != 0 {
            let data = &self.buffer[..remaining as usize * N];
            let (spi, dc, cs) = (&mut self.spi, &mut self.dc, &mut self.cs);
            Self::write_data_parts(spi, dc, cs, data)?;
        }

        Ok(())
    }
}

pub type CardputerDisplay<'a, SPI, DC, CS> =
    Display<Spi4WireInterface<'a, SPI, DC, CS>, CardputerSt7789, NoResetPin>;

pub fn build_cardputer_display<'a, SPI, DC, CS, RST, DELAY>(
    spi: SPI,
    dc: DC,
    cs: CS,
    rst: RST,
    buffer: &'a mut [u8],
    delay: &mut DELAY,
) -> Result<
    CardputerDisplay<'a, SPI, DC, CS>,
    mipidsi::InitError<
        DisplayInterfaceError<<SPI as SpiErrorType>::Error, DC::Error>,
        RST::Error,
    >,
>
where
    SPI: SpiBus<u8>,
    DC: OutputPin,
    CS: OutputPin,
    CS::Error: Into<DC::Error>,
    RST: OutputPin<Error = Infallible>,
    DELAY: embedded_hal::delay::DelayNs,
{
    let mut rst = rst;
    rst.set_high().map_err(mipidsi::InitError::ResetPin)?;
    delay.delay_us(1_000);
    rst.set_low().map_err(mipidsi::InitError::ResetPin)?;
    delay.delay_us(20_000);
    rst.set_high().map_err(mipidsi::InitError::ResetPin)?;
    delay.delay_us(120_000);

    let di = Spi4WireInterface::new(spi, dc, cs, buffer)
        .map_err(|e| mipidsi::InitError::Interface(DisplayInterfaceError::Pin(e)))?;

    Builder::new(CardputerSt7789, di)
        .display_size(LCD_WIDTH, LCD_HEIGHT)
        .display_offset(LCD_OFFSET_X, LCD_OFFSET_Y)
        .orientation(Orientation::new().rotate(Rotation::Deg90))
        .invert_colors(ColorInversion::Inverted)
        .init(delay)
}
