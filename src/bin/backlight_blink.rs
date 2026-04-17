#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

use cardputer_rs::{
    board::{Board, pins},
    init_logging,
};
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use esp_backtrace as _;
use log::info;

// Required by the esp-idf bootloader image format.
esp_bootloader_esp_idf::esp_app_desc!();

#[allow(
    clippy::large_stack_frames,
    reason = "main is a common place to stage board bring-up state."
)]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    init_logging();

    let mut board = Board::init();

    info!("embassy scheduler started on ESP32-S3");
    info!("blinking LCD backlight on GPIO{}", pins::LCD_BACKLIGHT);

    let _ = spawner;

    loop {
        board.display.backlight.toggle();
        info!("backlight blink heartbeat");
        Timer::after(Duration::from_millis(500)).await;
    }
}
