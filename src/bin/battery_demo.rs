#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

use core::fmt::Write;

use cardputer_rs::{
    battery::{battery_level_percent_from_mv, battery_voltage_mv_from_adc_mv},
    board::{Board, pins},
    display::build_cardputer_display,
    init_logging,
};
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_6X10, ascii::FONT_10X20},
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{PrimitiveStyle, PrimitiveStyleBuilder, Rectangle},
    text::Text,
};
use esp_backtrace as _;
use esp_hal::analog::adc::{Adc, AdcCalCurve, AdcConfig, Attenuation};
use heapless::String;
use log::info;

esp_bootloader_esp_idf::esp_app_desc!();

const PANEL_BG: Rgb565 = Rgb565::new(0, 3, 2);
const DYNAMIC_RECT: Rectangle = Rectangle::new(Point::new(18, 42), Size::new(192, 70));
const DYNAMIC_FB_W: usize = 192;
const DYNAMIC_FB_H: usize = 70;

static mut DYNAMIC_FB: [Rgb565; DYNAMIC_FB_W * DYNAMIC_FB_H] =
    [PANEL_BG; DYNAMIC_FB_W * DYNAMIC_FB_H];

#[derive(Clone, Copy)]
struct BatteryReading {
    adc_mv: u16,
    battery_mv: u16,
    percent: u8,
}

struct FrameBuffer<'a> {
    pixels: &'a mut [Rgb565],
    width: usize,
    height: usize,
}

impl<'a> FrameBuffer<'a> {
    fn new(pixels: &'a mut [Rgb565], width: usize, height: usize) -> Self {
        Self {
            pixels,
            width,
            height,
        }
    }
}

impl OriginDimensions for FrameBuffer<'_> {
    fn size(&self) -> Size {
        Size::new(self.width as u32, self.height as u32)
    }
}

impl DrawTarget for FrameBuffer<'_> {
    type Color = Rgb565;
    type Error = core::convert::Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(point, color) in pixels {
            if point.x < 0 || point.y < 0 {
                continue;
            }
            let x = point.x as usize;
            let y = point.y as usize;
            if x >= self.width || y >= self.height {
                continue;
            }
            self.pixels[y * self.width + x] = color;
        }
        Ok(())
    }

    fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
        self.pixels.fill(color);
        Ok(())
    }
}

#[allow(
    clippy::large_stack_frames,
    reason = "main is a common place to stage board bring-up state."
)]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    init_logging();

    let _spawner = spawner;
    let Board {
        mut delay,
        display,
        adc1,
        battery_adc,
        ..
    } = Board::init();

    let cardputer_rs::board::DisplayParts {
        backlight: _backlight,
        rst,
        dc,
        cs,
        spi,
    } = display;
    let mut display_buf = [0u8; 512];
    let mut display = build_cardputer_display(spi, dc, cs, rst, &mut display_buf, &mut delay)
        .expect("failed to init Cardputer display");

    draw_static_ui(&mut display).expect("failed to draw battery static UI");

    let mut adc_config = AdcConfig::new();
    let mut battery_pin =
        adc_config.enable_pin_with_cal::<_, AdcCalCurve<_>>(battery_adc, Attenuation::_11dB);
    let mut adc1 = Adc::new(adc1, adc_config);

    info!("battery demo ready, adc gpio={}", pins::BATTERY_ADC);

    loop {
        let adc_mv = adc1.read_blocking(&mut battery_pin);
        let battery_mv = battery_voltage_mv_from_adc_mv(adc_mv);
        let percent = battery_level_percent_from_mv(battery_mv);
        let reading = BatteryReading {
            adc_mv,
            battery_mv,
            percent,
        };

        draw_dynamic_ui(&mut display, reading).expect("failed to draw battery UI");
        Timer::after(Duration::from_millis(250)).await;
    }
}

fn draw_static_ui<D>(display: &mut D) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let title_style = MonoTextStyle::new(&FONT_10X20, Rgb565::WHITE);

    display.clear(Rgb565::BLACK)?;

    Rectangle::new(Point::new(8, 8), Size::new(224, 119))
        .into_styled(
            PrimitiveStyleBuilder::new()
                .stroke_color(Rgb565::new(10, 26, 14))
                .stroke_width(2)
                .fill_color(PANEL_BG)
                .build(),
        )
        .draw(display)?;

    Text::new("Battery ADC", Point::new(18, 28), title_style).draw(display)?;
    Ok(())
}

fn draw_dynamic_ui<D>(display: &mut D, reading: BatteryReading) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let pixels = unsafe { &mut *core::ptr::addr_of_mut!(DYNAMIC_FB) };
    let mut canvas = FrameBuffer::new(pixels, DYNAMIC_FB_W, DYNAMIC_FB_H);
    let body_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(20, 56, 31));
    let dim_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(16, 28, 20));

    let _ = canvas.clear(PANEL_BG);
    let mut line = String::<48>::new();
    let _ = write!(line, "Batt {:4} mV", reading.battery_mv);
    let _ = Text::new(&line, Point::new(0, 10), body_style).draw(&mut canvas);

    line.clear();
    let _ = write!(line, "Level {:3}%", reading.percent);
    let _ = Text::new(&line, Point::new(0, 24), body_style).draw(&mut canvas);

    line.clear();
    let _ = write!(line, "ADCmv {:4}", reading.adc_mv);
    let _ = Text::new(&line, Point::new(0, 44), dim_style).draw(&mut canvas);

    line.clear();
    let _ = write!(line, "Ratio x2.0");
    let _ = Text::new(&line, Point::new(0, 58), dim_style).draw(&mut canvas);

    draw_battery_bar(&mut canvas, reading.percent);
    display.fill_contiguous(&DYNAMIC_RECT, canvas.pixels.iter().copied())
}

fn draw_battery_bar<D>(display: &mut D, percent: u8)
where
    D: DrawTarget<Color = Rgb565>,
{
    let outline = PrimitiveStyle::with_stroke(Rgb565::new(10, 26, 31), 2);
    let fill = PrimitiveStyle::with_fill(Rgb565::new(31, 48, 8));

    Rectangle::new(Point::new(132, 4), Size::new(54, 28))
        .into_styled(outline)
        .draw(display)
        .ok();
    Rectangle::new(Point::new(186, 12), Size::new(6, 12))
        .into_styled(outline)
        .draw(display)
        .ok();

    let width = ((percent as u32) * 48 / 100) as u32;
    Rectangle::new(Point::new(135, 7), Size::new(width, 22))
        .into_styled(fill)
        .draw(display)
        .ok();
}
