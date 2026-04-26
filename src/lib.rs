#![no_std]

pub mod audio;
pub mod battery;
pub mod ble;
pub mod board;
pub mod buddy;
pub mod display;
pub mod imu;
pub mod keyboard;
pub mod recording;
pub mod recording_decode;
pub mod sdcard;
pub mod track;

pub fn init_logging() {
    esp_println::logger::init_logger_from_env();
}
