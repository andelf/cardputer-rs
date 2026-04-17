use embedded_hal::i2c::I2c;

pub const ES8311_ADDRESS: u8 = 0x18;
pub const WAV_HEADER_LEN: usize = 44;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WavFormat {
    pub audio_format: u16,
    pub channels: u16,
    pub sample_rate_hz: u32,
    pub byte_rate: u32,
    pub block_align: u16,
    pub bits_per_sample: u16,
    pub data_offset: u32,
    pub data_bytes: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavParseError {
    TooShort,
    InvalidRiff,
    InvalidWave,
    MissingFmt,
    MissingData,
    InvalidChunk,
}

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

    pub fn init_speaker_path(&mut self) -> Result<(), E> {
        self.write_reg(RESET_REG00, 0x80)?;
        self.write_reg(CLK_MANAGER_REG01, 0xB5)?;
        self.write_reg(CLK_MANAGER_REG02, 0x18)?;
        self.configure_i2s_16bit()?;
        self.write_reg(SYSTEM_REG0D, 0x01)?;
        self.write_reg(SYSTEM_REG12, 0x00)?;
        self.write_reg(SYSTEM_REG13, 0x10)?;
        self.write_reg(DAC_REG32, 0xBF)?;
        self.write_reg(DAC_REG37, 0x08)?;

        Ok(())
    }

    pub fn init_speaker_path_16khz(&mut self) -> Result<(), E> {
        self.write_reg(RESET_REG00, 0x1F)?;
        self.write_reg(RESET_REG00, 0x00)?;
        self.write_reg(RESET_REG00, 0x80)?;
        self.configure_clock_for_16khz_from_sclk()?;
        self.configure_i2s_16bit()?;
        self.write_reg(SYSTEM_REG0D, 0x01)?;
        self.write_reg(SYSTEM_REG12, 0x00)?;
        self.write_reg(SYSTEM_REG13, 0x10)?;
        self.write_reg(DAC_REG32, 0xBF)?;
        self.write_reg(DAC_REG37, 0x08)?;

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

pub fn wav_header_pcm_mono_16bit(sample_rate_hz: u32, data_bytes: u32) -> [u8; WAV_HEADER_LEN] {
    let mut header = [0u8; WAV_HEADER_LEN];
    let riff_size = 36 + data_bytes;
    let byte_rate = sample_rate_hz * 2;
    let block_align = 2u16;
    let bits_per_sample = 16u16;

    header[0..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&riff_size.to_le_bytes());
    header[8..12].copy_from_slice(b"WAVE");
    header[12..16].copy_from_slice(b"fmt ");
    header[16..20].copy_from_slice(&16u32.to_le_bytes());
    header[20..22].copy_from_slice(&1u16.to_le_bytes());
    header[22..24].copy_from_slice(&1u16.to_le_bytes());
    header[24..28].copy_from_slice(&sample_rate_hz.to_le_bytes());
    header[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    header[32..34].copy_from_slice(&block_align.to_le_bytes());
    header[34..36].copy_from_slice(&bits_per_sample.to_le_bytes());
    header[36..40].copy_from_slice(b"data");
    header[40..44].copy_from_slice(&data_bytes.to_le_bytes());

    header
}

pub fn parse_wav_header(bytes: &[u8]) -> Result<WavFormat, WavParseError> {
    if bytes.len() < 12 {
        return Err(WavParseError::TooShort);
    }

    if &bytes[0..4] != b"RIFF" {
        return Err(WavParseError::InvalidRiff);
    }

    if &bytes[8..12] != b"WAVE" {
        return Err(WavParseError::InvalidWave);
    }

    let mut offset = 12usize;
    let mut fmt = None;
    let mut data = None;

    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_len =
            u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        offset += 8;

        if chunk_id == b"data" {
            data = Some((offset as u32, chunk_len as u32));
            break;
        }

        if offset + chunk_len > bytes.len() {
            return Err(WavParseError::InvalidChunk);
        }

        match chunk_id {
            b"fmt " => {
                if chunk_len < 16 {
                    return Err(WavParseError::InvalidChunk);
                }
                let payload = &bytes[offset..offset + chunk_len];
                fmt = Some((
                    u16::from_le_bytes(payload[0..2].try_into().unwrap()),
                    u16::from_le_bytes(payload[2..4].try_into().unwrap()),
                    u32::from_le_bytes(payload[4..8].try_into().unwrap()),
                    u32::from_le_bytes(payload[8..12].try_into().unwrap()),
                    u16::from_le_bytes(payload[12..14].try_into().unwrap()),
                    u16::from_le_bytes(payload[14..16].try_into().unwrap()),
                ));
            }
            _ => {}
        }

        offset += chunk_len + (chunk_len & 1);
    }

    let (audio_format, channels, sample_rate_hz, byte_rate, block_align, bits_per_sample) =
        fmt.ok_or(WavParseError::MissingFmt)?;
    let (data_offset, data_bytes) = data.ok_or(WavParseError::MissingData)?;

    Ok(WavFormat {
        audio_format,
        channels,
        sample_rate_hz,
        byte_rate,
        block_align,
        bits_per_sample,
        data_offset,
        data_bytes,
    })
}
