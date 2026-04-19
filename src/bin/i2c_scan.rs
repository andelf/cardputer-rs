#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

use cardputer_rs::init_logging;
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock,
    i2c::master::{Config as I2cConfig, I2c},
    interrupt::software::SoftwareInterruptControl,
    time::Rate,
    timer::timg::TimerGroup,
};

// Required by the esp-idf bootloader image format.
esp_bootloader_esp_idf::esp_app_desc!();

#[allow(
    clippy::large_stack_frames,
    reason = "main is a common place to stage board bring-up state."
)]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    init_logging();

    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    let sw_int = SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    esp_rtos::start(timg0.timer0, sw_int.software_interrupt0);

    let i2c_config = I2cConfig::default().with_frequency(Rate::from_khz(100));
    let mut i2c = I2c::new(peripherals.I2C0, i2c_config)
        .expect("failed to create I2C0")
        .with_sda(peripherals.GPIO8)
        .with_scl(peripherals.GPIO9);

    let _ = spawner;

    esp_println::println!("I2C scan on GPIO8/GPIO9");
    esp_println::println!();

    let mut found = [false; 128];
    let mut found_count = 0usize;

    for address in 0x08u8..0x78u8 {
        let mut probe = [0u8; 1];

        if i2c.read(address, &mut probe).is_ok() {
            found[address as usize] = true;
            found_count += 1;
        }

        Timer::after(Duration::from_millis(2)).await;
    }

    esp_println::print!("     ");
    for low in 0x00u8..0x10u8 {
        esp_println::print!("{:02x} ", low);
    }
    esp_println::println!();

    for row in 0x00u8..0x08u8 {
        let base = row << 4;
        esp_println::print!("{:02x}: ", base);

        for col in 0x00u8..0x10u8 {
            let address = base | col;

            if !(0x08..0x78).contains(&address) {
                esp_println::print!("   ");
            } else if found[address as usize] {
                esp_println::print!("{:02x} ", address);
            } else {
                esp_println::print!("-- ");
            }
        }

        esp_println::println!();
    }

    esp_println::println!();
    if found_count == 0 {
        esp_println::println!("No I2C devices acknowledged on GPIO8/GPIO9");
    } else {
        esp_println::println!("I2C scan complete, {} device(s) responded", found_count);
    }

    loop {
        Timer::after(Duration::from_secs(1)).await;
    }
}
