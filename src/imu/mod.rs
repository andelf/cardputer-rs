use embedded_hal::{delay::DelayNs, i2c::I2c};

mod bmi270_config;

use bmi270_config::BMI270_CONFIG_FILE;

pub const BMI270_ADDRESS: u8 = 0x69;
pub const BMI270_CHIP_ID: u8 = 0x24;

const REG_CHIP_ID: u8 = 0x00;
const REG_STATUS: u8 = 0x03;
const REG_ACC_X_LSB: u8 = 0x0C;
const REG_GYR_X_LSB: u8 = 0x12;
const REG_TEMPERATURE_0: u8 = 0x22;
const REG_INTERNAL_STATUS: u8 = 0x21;
const REG_ACC_CONF: u8 = 0x40;
const REG_ACC_RANGE: u8 = 0x41;
const REG_GYR_CONF: u8 = 0x42;
const REG_GYR_RANGE: u8 = 0x43;
const REG_INIT_CTRL: u8 = 0x59;
const REG_INIT_ADDR_0: u8 = 0x5B;
const REG_INIT_DATA: u8 = 0x5E;
const REG_PWR_CONF: u8 = 0x7C;
const REG_PWR_CTRL: u8 = 0x7D;
const REG_CMD: u8 = 0x7E;

const CMD_SOFT_RESET: u8 = 0xB6;
const INTERNAL_STATUS_INIT_OK: u8 = 0x01;
const CONFIG_CHUNK_LEN: usize = 32;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Axis3 {
    pub x: i16,
    pub y: i16,
    pub z: i16,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ImuSample {
    pub accel: Axis3,
    pub gyro: Axis3,
    pub temperature_raw: i16,
}

impl ImuSample {
    pub fn temperature_celsius(self) -> f32 {
        23.0 + (self.temperature_raw as f32 / 512.0)
    }
}

#[derive(Debug)]
pub enum Error<E> {
    I2c(E),
    InvalidChipId(u8),
    InternalStatus(u8),
}

pub struct Bmi270<I2C> {
    i2c: I2C,
    address: u8,
}

impl<I2C, E> Bmi270<I2C>
where
    I2C: I2c<Error = E>,
{
    pub fn new(i2c: I2C) -> Self {
        Self::new_with_address(i2c, BMI270_ADDRESS)
    }

    pub fn new_with_address(i2c: I2C, address: u8) -> Self {
        Self { i2c, address }
    }

    pub fn release(self) -> I2C {
        self.i2c
    }

    pub fn chip_id(&mut self) -> Result<u8, Error<E>> {
        self.read_reg(REG_CHIP_ID).map_err(Error::I2c)
    }

    pub fn status(&mut self) -> Result<u8, Error<E>> {
        self.read_reg(REG_STATUS).map_err(Error::I2c)
    }

    pub fn init<DELAY>(&mut self, delay: &mut DELAY) -> Result<(), Error<E>>
    where
        DELAY: DelayNs,
    {
        let chip_id = self.chip_id()?;
        if chip_id != BMI270_CHIP_ID {
            return Err(Error::InvalidChipId(chip_id));
        }

        self.write_reg(REG_CMD, CMD_SOFT_RESET)
            .map_err(Error::I2c)?;
        delay.delay_ms(10);

        self.write_reg(REG_PWR_CONF, 0x00).map_err(Error::I2c)?;
        delay.delay_ms(1);
        self.write_reg(REG_INIT_CTRL, 0x00).map_err(Error::I2c)?;

        self.upload_config().map_err(Error::I2c)?;

        self.write_reg(REG_INIT_CTRL, 0x01).map_err(Error::I2c)?;
        delay.delay_ms(20);

        let mut internal_status = 0;
        for _ in 0..20 {
            internal_status = self.read_reg(REG_INTERNAL_STATUS).map_err(Error::I2c)?;
            if internal_status == INTERNAL_STATUS_INIT_OK {
                break;
            }
            delay.delay_ms(10);
        }
        if internal_status != INTERNAL_STATUS_INIT_OK {
            return Err(Error::InternalStatus(internal_status));
        }

        // Match a common accel/gyro streaming setup after config load.
        self.write_reg(REG_ACC_CONF, 0xA8).map_err(Error::I2c)?;
        self.write_reg(REG_ACC_RANGE, 0x02).map_err(Error::I2c)?;
        self.write_reg(REG_GYR_CONF, 0xE9).map_err(Error::I2c)?;
        self.write_reg(REG_GYR_RANGE, 0x00).map_err(Error::I2c)?;
        self.write_reg(REG_PWR_CTRL, 0x0E).map_err(Error::I2c)?;
        delay.delay_ms(5);

        Ok(())
    }

    pub fn read_sample(&mut self) -> Result<ImuSample, Error<E>> {
        let mut accel = [0u8; 6];
        let mut gyro = [0u8; 6];
        let mut temperature = [0u8; 2];

        self.read_regs(REG_ACC_X_LSB, &mut accel)
            .map_err(Error::I2c)?;
        self.read_regs(REG_GYR_X_LSB, &mut gyro)
            .map_err(Error::I2c)?;
        self.read_regs(REG_TEMPERATURE_0, &mut temperature)
            .map_err(Error::I2c)?;

        Ok(ImuSample {
            accel: Axis3 {
                x: i16::from_le_bytes([accel[0], accel[1]]),
                y: i16::from_le_bytes([accel[2], accel[3]]),
                z: i16::from_le_bytes([accel[4], accel[5]]),
            },
            gyro: Axis3 {
                x: i16::from_le_bytes([gyro[0], gyro[1]]),
                y: i16::from_le_bytes([gyro[2], gyro[3]]),
                z: i16::from_le_bytes([gyro[4], gyro[5]]),
            },
            temperature_raw: i16::from_le_bytes(temperature),
        })
    }

    fn upload_config(&mut self) -> Result<(), E> {
        for (offset, chunk) in BMI270_CONFIG_FILE.chunks(CONFIG_CHUNK_LEN).enumerate() {
            let byte_offset = offset * CONFIG_CHUNK_LEN;
            let addr0 = ((byte_offset >> 1) & 0x0F) as u8;
            let addr1 = (byte_offset >> 5) as u8;
            self.write_regs(REG_INIT_ADDR_0, &[addr0, addr1])?;
            self.write_regs(REG_INIT_DATA, chunk)?;
        }
        Ok(())
    }

    fn read_reg(&mut self, reg: u8) -> Result<u8, E> {
        let mut buf = [0u8; 1];
        self.i2c.write_read(self.address, &[reg], &mut buf)?;
        Ok(buf[0])
    }

    fn read_regs(&mut self, reg: u8, buf: &mut [u8]) -> Result<(), E> {
        self.i2c.write_read(self.address, &[reg], buf)
    }

    fn write_reg(&mut self, reg: u8, value: u8) -> Result<(), E> {
        self.i2c.write(self.address, &[reg, value])
    }

    fn write_regs(&mut self, reg: u8, payload: &[u8]) -> Result<(), E> {
        let mut buf = [0u8; CONFIG_CHUNK_LEN + 1];
        let len = payload.len();
        buf[0] = reg;
        buf[1..=len].copy_from_slice(payload);
        self.i2c.write(self.address, &buf[..=len])
    }
}
