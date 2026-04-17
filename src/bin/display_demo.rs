#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

use cardputer_rs::{board::pins, init_logging};
use display_interface_spi::SPIInterface;
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_10X20, ascii::FONT_6X10},
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{Circle, Line, PrimitiveStyle, PrimitiveStyleBuilder, Rectangle, Triangle},
    text::Text,
};
use embedded_hal_bus::spi::ExclusiveDevice;
use esp_backtrace as _;
use esp_hal::{
    Blocking,
    clock::CpuClock,
    delay::Delay,
    gpio::{Level, Output, OutputConfig},
    spi::{
        Mode,
        master::{Config as SpiConfig, Spi},
    },
    time::Rate,
    timer::timg::TimerGroup,
};
use log::info;
use mipidsi08::{
    Builder,
    models::ST7789,
    options::{ColorInversion, Orientation, Rotation},
};

const DISPLAY_WIDTH: u16 = 135;
const DISPLAY_HEIGHT: u16 = 240;
const DISPLAY_OFFSET_X: u16 = 52;
const DISPLAY_OFFSET_Y: u16 = 40;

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
    esp_rtos::start(timg0.timer0);

    let _spawner = spawner;
    let _backlight =
        Output::new(peripherals.GPIO38, Level::High, OutputConfig::default());

    let rst = Output::new(peripherals.GPIO33, Level::High, OutputConfig::default());
    let dc = Output::new(peripherals.GPIO34, Level::Low, OutputConfig::default());
    let cs = Output::new(peripherals.GPIO37, Level::Low, OutputConfig::default());

    let spi: Spi<'_, Blocking> = Spi::new(
        peripherals.SPI3,
        SpiConfig::default()
            .with_frequency(Rate::from_mhz(40))
            .with_mode(Mode::_0),
    )
    .expect("failed to create SPI3")
    .with_sck(peripherals.GPIO36)
    .with_mosi(peripherals.GPIO35);

    let spi_device = ExclusiveDevice::new_no_delay(spi, cs)
        .expect("failed to build exclusive SPI device");
    let di = SPIInterface::new(spi_device, dc);

    let mut delay = Delay::new();
    let mut display = Builder::new(ST7789, di)
        .display_size(DISPLAY_WIDTH, DISPLAY_HEIGHT)
        .display_offset(DISPLAY_OFFSET_X, DISPLAY_OFFSET_Y)
        .orientation(Orientation::new().rotate(Rotation::Deg90))
        .invert_colors(ColorInversion::Inverted)
        .reset_pin(rst)
        .init(&mut delay)
        .expect("failed to init ST7789 via mipidsi 0.8");

    info!(
        "display demo init done, pins: bl={} rst={} dc={} mosi={} sck={} cs={}, offset=({}, {})",
        pins::LCD_BACKLIGHT,
        pins::LCD_RESET,
        pins::LCD_RS,
        pins::LCD_MOSI,
        pins::LCD_SCK,
        pins::LCD_CS,
        DISPLAY_OFFSET_X,
        DISPLAY_OFFSET_Y
    );

    draw_demo(&mut display).expect("failed to draw demo");

    loop {
        Timer::after(Duration::from_secs(1)).await;
    }
}

fn draw_demo<D>(display: &mut D) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let title_style = MonoTextStyle::new(&FONT_10X20, Rgb565::WHITE);
    let body_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(24, 52, 31));

    let frame_style = PrimitiveStyleBuilder::new()
        .stroke_color(Rgb565::new(12, 40, 30))
        .stroke_width(2)
        .fill_color(Rgb565::new(1, 6, 8))
        .build();

    let accent_stroke = PrimitiveStyle::with_stroke(Rgb565::CYAN, 2);
    let accent_fill = PrimitiveStyle::with_fill(Rgb565::MAGENTA);
    let sun_style = PrimitiveStyleBuilder::new()
        .stroke_color(Rgb565::YELLOW)
        .stroke_width(2)
        .fill_color(Rgb565::new(31, 48, 0))
        .build();

    display.clear(Rgb565::BLACK)?;

    Rectangle::new(Point::new(8, 8), Size::new(224, 119))
        .into_styled(frame_style)
        .draw(display)?;

    Text::new("Hello World", Point::new(20, 34), title_style).draw(display)?;
    Text::new("Cardputer display online", Point::new(20, 54), body_style).draw(display)?;
    Text::new("embedded-graphics demo", Point::new(20, 68), body_style).draw(display)?;

    Line::new(Point::new(18, 78), Point::new(220, 78))
        .into_styled(accent_stroke)
        .draw(display)?;

    Rectangle::new(Point::new(20, 88), Size::new(46, 24))
        .into_styled(PrimitiveStyle::with_fill(Rgb565::RED))
        .draw(display)?;
    Circle::new(Point::new(88, 84), 30)
        .into_styled(sun_style)
        .draw(display)?;
    Triangle::new(
        Point::new(146, 112),
        Point::new(176, 86),
        Point::new(208, 112),
    )
    .into_styled(accent_fill)
    .draw(display)?;

    Rectangle::new(Point::new(12, 16), Size::new(6, 96))
        .into_styled(PrimitiveStyle::with_fill(Rgb565::GREEN))
        .draw(display)?;

    Ok(())
}
