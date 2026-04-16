use embedded_hal::i2c::I2c;

pub const ES8311_ADDRESS: u8 = 0x18;

const RESET_REG00: u8 = 0x00;
const CLK_MANAGER_REG01: u8 = 0x01;
const CLK_MANAGER_REG02: u8 = 0x02;
const CLK_MANAGER_REG03: u8 = 0x03;
const CLK_MANAGER_REG04: u8 = 0x04;
const CLK_MANAGER_REG05: u8 = 0x05;
const CLK_MANAGER_REG06: u8 = 0x06;
const CLK_MANAGER_REG07: u8 = 0x07;
const CLK_MANAGER_REG08: u8 = 0x08;
const SDPIN_REG09: u8 = 0x09;
const SDPOUT_REG0A: u8 = 0x0A;
const SYSTEM_REG0D: u8 = 0x0D;
const SYSTEM_REG0E: u8 = 0x0E;
const SYSTEM_REG12: u8 = 0x12;
const SYSTEM_REG13: u8 = 0x13;
const SYSTEM_REG14: u8 = 0x14;
const ADC_REG16: u8 = 0x16;
const ADC_REG17: u8 = 0x17;
const ADC_REG1C: u8 = 0x1C;
const DAC_REG32: u8 = 0x32;
const DAC_REG37: u8 = 0x37;

pub struct Es8311<I2C> {
    i2c: I2C,
}

impl<I2C, E> Es8311<I2C>
where
    I2C: I2c<Error = E>,
{
    pub fn new(i2c: I2C) -> Self {
        Self { i2c }
    }

    pub fn release(self) -> I2C {
        self.i2c
    }

    pub fn init_microphone_path(&mut self) -> Result<(), E> {
        self.write_reg(RESET_REG00, 0x1F)?;
        self.write_reg(RESET_REG00, 0x00)?;
        self.write_reg(RESET_REG00, 0x80)?;

        self.configure_clock_for_16khz_from_sclk()?;
        self.configure_i2s_16bit()?;

        self.write_reg(SYSTEM_REG0D, 0x01)?;
        self.write_reg(SYSTEM_REG0E, 0x02)?;
        self.write_reg(SYSTEM_REG12, 0x00)?;
        self.write_reg(SYSTEM_REG13, 0x10)?;
        self.write_reg(ADC_REG1C, 0x6A)?;
        self.write_reg(DAC_REG37, 0x08)?;

        self.enable_analog_microphone()?;
        self.set_microphone_gain_db(24)?;
        self.set_output_volume(0)?;

        Ok(())
    }

    pub fn set_microphone_gain_db(&mut self, gain_db: u8) -> Result<(), E> {
        let step = (gain_db / 6).min(7);
        self.write_reg(ADC_REG16, step)
    }

    pub fn set_output_volume(&mut self, volume_percent: u8) -> Result<(), E> {
        let volume = volume_percent.min(100);
        let reg = if volume == 0 {
            0
        } else {
            ((u16::from(volume) * 256) / 100).saturating_sub(1) as u8
        };
        self.write_reg(DAC_REG32, reg)
    }

    fn enable_analog_microphone(&mut self) -> Result<(), E> {
        self.write_reg(ADC_REG17, 0xC8)?;
        self.write_reg(SYSTEM_REG14, 0x1A)
    }

    fn configure_i2s_16bit(&mut self) -> Result<(), E> {
        let reg09 = 3 << 2;
        let reg0a = 3 << 2;

        self.write_reg(SDPIN_REG09, reg09)?;
        self.write_reg(SDPOUT_REG0A, reg0a)?;
        Ok(())
    }

    fn configure_clock_for_16khz_from_sclk(&mut self) -> Result<(), E> {
        let reg01 = 0x3F | (1 << 7);
        self.write_reg(CLK_MANAGER_REG01, reg01)?;

        let reg06 = self.read_reg(CLK_MANAGER_REG06)? & !0x20;
        self.write_reg(CLK_MANAGER_REG06, reg06)?;

        self.write_reg(CLK_MANAGER_REG02, 0x00)?;
        self.write_reg(CLK_MANAGER_REG03, 0x10)?;
        self.write_reg(CLK_MANAGER_REG04, 0x10)?;
        self.write_reg(CLK_MANAGER_REG05, 0x00)?;
        self.write_reg(CLK_MANAGER_REG06, 0x03)?;
        self.write_reg(CLK_MANAGER_REG07, 0x00)?;
        self.write_reg(CLK_MANAGER_REG08, 0xFF)?;

        Ok(())
    }

    fn read_reg(&mut self, reg: u8) -> Result<u8, E> {
        let mut buf = [0u8; 1];
        self.i2c.write_read(ES8311_ADDRESS, &[reg], &mut buf)?;
        Ok(buf[0])
    }

    fn write_reg(&mut self, reg: u8, value: u8) -> Result<(), E> {
        self.i2c.write(ES8311_ADDRESS, &[reg, value])
    }
}
