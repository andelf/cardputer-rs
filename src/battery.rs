pub const CARDPUTER_BATTERY_ADC_RATIO: f32 = 2.0;
pub const BATTERY_LEVEL_MIN_MV: u16 = 3300;
pub const BATTERY_LEVEL_MAX_MV: u16 = 4150;

pub fn battery_voltage_mv_from_adc_mv(adc_mv: u16) -> u16 {
    ((adc_mv as f32) * CARDPUTER_BATTERY_ADC_RATIO) as u16
}

pub fn battery_level_percent_from_mv(mv: u16) -> u8 {
    let level =
        ((mv as i32 - BATTERY_LEVEL_MIN_MV as i32) * 100) / (BATTERY_LEVEL_MAX_MV as i32 - 3350);
    level.clamp(0, 100) as u8
}
