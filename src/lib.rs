#![no_std]

pub mod board;

pub fn init_logging() {
    esp_println::logger::init_logger_from_env();
}
