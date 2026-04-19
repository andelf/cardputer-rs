#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

use core::fmt::Write;

use cardputer_rs::{
    board::{Board, pins},
    display::build_cardputer_display,
    imu::{Axis3, Bmi270, Error as ImuError, ImuSample},
    init_logging,
};
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_10X20, ascii::FONT_6X10},
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{Circle, PrimitiveStyle, PrimitiveStyleBuilder, Rectangle},
    text::Text,
};
use esp_backtrace as _;
use heapless::String;
use log::info;

esp_bootloader_esp_idf::esp_app_desc!();

const PANEL_ORIGIN: Point = Point::new(6, 6);
const PANEL_SIZE: Size = Size::new(228, 123);
const TEXT_RECT: Rectangle = Rectangle::new(Point::new(14, 30), Size::new(136, 88));
const BALL_RECT: Rectangle = Rectangle::new(Point::new(154, 40), Size::new(64, 64));
const PANEL_BG: Rgb565 = Rgb565::new(0, 3, 2);
const TEXT_FB_W: usize = 136;
const TEXT_FB_H: usize = 88;
const BALL_FB_W: usize = 64;
const BALL_FB_H: usize = 64;

static mut TEXT_FB: [Rgb565; TEXT_FB_W * TEXT_FB_H] = [PANEL_BG; TEXT_FB_W * TEXT_FB_H];
static mut BALL_FB: [Rgb565; BALL_FB_W * BALL_FB_H] = [PANEL_BG; BALL_FB_W * BALL_FB_H];

#[derive(Clone, Copy)]
struct UiState {
    chip_id: u8,
    raw: ImuSample,
    filtered: FilteredSample,
    status: u8,
    ok: bool,
}

#[derive(Clone, Copy, Default)]
struct Axis3f {
    x: f32,
    y: f32,
    z: f32,
}

#[derive(Clone, Copy, Default)]
struct FilteredSample {
    accel: Axis3f,
    gyro: Axis3f,
    temperature_c: f32,
}

struct Kalman1D {
    q: f32,
    r: f32,
    p: f32,
    x: f32,
    ready: bool,
}

impl Kalman1D {
    const fn new(q: f32, r: f32, p: f32) -> Self {
        Self {
            q,
            r,
            p,
            x: 0.0,
            ready: false,
        }
    }

    fn update(&mut self, measurement: f32) -> f32 {
        if !self.ready {
            self.x = measurement;
            self.ready = true;
            return self.x;
        }

        self.p += self.q;
        let k = self.p / (self.p + self.r);
        self.x += k * (measurement - self.x);
        self.p *= 1.0 - k;
        self.x
    }
}

struct AxisKalman {
    x: Kalman1D,
    y: Kalman1D,
    z: Kalman1D,
}

impl AxisKalman {
    const fn new(q: f32, r: f32, p: f32) -> Self {
        Self {
            x: Kalman1D::new(q, r, p),
            y: Kalman1D::new(q, r, p),
            z: Kalman1D::new(q, r, p),
        }
    }

    fn update_i16(&mut self, axis: Axis3) -> Axis3f {
        Axis3f {
            x: self.x.update(axis.x as f32),
            y: self.y.update(axis.y as f32),
            z: self.z.update(axis.z as f32),
        }
    }
}

struct ImuKalman {
    accel: AxisKalman,
    gyro: AxisKalman,
    temp: Kalman1D,
}

impl ImuKalman {
    const fn new() -> Self {
        Self {
            accel: AxisKalman::new(10.0, 320.0, 1.0),
            gyro: AxisKalman::new(24.0, 600.0, 1.0),
            temp: Kalman1D::new(0.2, 8.0, 1.0),
        }
    }

    fn update(&mut self, sample: ImuSample) -> FilteredSample {
        FilteredSample {
            accel: self.accel.update_i16(sample.accel),
            gyro: self.gyro.update_i16(sample.gyro),
            temperature_c: self.temp.update(sample.temperature_celsius()),
        }
    }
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
    let mut board = Board::init();

    let cardputer_rs::board::DisplayParts {
        backlight,
        rst,
        dc,
        cs,
        spi,
    } = board.display;
    let mut display_buf = [0u8; 512];
    let mut display = build_cardputer_display(
        spi,
        dc,
        cs,
        rst,
        &mut display_buf,
        &mut board.delay,
    )
    .expect("failed to init Cardputer display");
    let _backlight = backlight;

    let mut imu = Bmi270::new(board.i2c);
    imu.init(&mut board.delay).expect("failed to init BMI270");
    let chip_id = imu.chip_id().expect("failed to read BMI270 chip id");

    info!(
        "imu kalman demo ready, i2c(sda={} scl={}) addr=0x69 chip=0x{:02X}",
        pins::I2C_SDA,
        pins::I2C_SCL,
        chip_id
    );

    let mut filters = ImuKalman::new();
    let mut state = UiState {
        chip_id,
        raw: ImuSample::default(),
        filtered: FilteredSample::default(),
        status: 0,
        ok: true,
    };

    draw_static_ui(&mut display).expect("failed to draw IMU static UI");

    loop {
        match imu.read_sample() {
            Ok(sample) => {
                state.raw = sample;
                state.filtered = filters.update(sample);
                state.status = imu.status().unwrap_or(0);
                state.ok = true;
            }
            Err(ImuError::I2c(_)) => {
                state.ok = false;
            }
            Err(_) => {
                state.ok = false;
            }
        }

        draw_dynamic_ui(&mut display, state).expect("failed to draw IMU UI");
        Timer::after(Duration::from_millis(50)).await;
    }
}

fn draw_static_ui<D>(display: &mut D) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let title_style = MonoTextStyle::new(&FONT_10X20, Rgb565::WHITE);
    let dim_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(16, 28, 20));

    display.clear(Rgb565::BLACK)?;

    Rectangle::new(PANEL_ORIGIN, PANEL_SIZE)
        .into_styled(
            PrimitiveStyleBuilder::new()
                .stroke_color(Rgb565::new(10, 26, 14))
                .stroke_width(2)
                .fill_color(PANEL_BG)
                .build(),
        )
        .draw(display)?;

    Text::new("BMI270 Kalman", Point::new(16, 24), title_style).draw(display)?;
    Text::new("filtered accel/gyro", Point::new(16, 36), dim_style).draw(display)?;

    Circle::new(Point::new(160, 46), 52)
        .into_styled(PrimitiveStyle::with_stroke(Rgb565::new(10, 26, 31), 2))
        .draw(display)?;

    Ok(())
}

fn draw_dynamic_ui<D>(display: &mut D, state: UiState) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let text_pixels = unsafe { &mut *core::ptr::addr_of_mut!(TEXT_FB) };
    let ball_pixels = unsafe { &mut *core::ptr::addr_of_mut!(BALL_FB) };
    let mut text_fb = FrameBuffer::new(text_pixels, TEXT_FB_W, TEXT_FB_H);
    let mut ball_fb = FrameBuffer::new(ball_pixels, BALL_FB_W, BALL_FB_H);

    draw_text_region(&mut text_fb, state);
    draw_ball_region(&mut ball_fb, state.filtered);

    display.fill_contiguous(&TEXT_RECT, text_fb.pixels.iter().copied())?;
    display.fill_contiguous(&BALL_RECT, ball_fb.pixels.iter().copied())?;

    Ok(())
}

fn draw_text_region(canvas: &mut FrameBuffer<'_>, state: UiState) {
    let body_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(20, 56, 31));
    let dim_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(16, 28, 20));
    let warn_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(31, 42, 8));

    let _ = canvas.clear(PANEL_BG);

    let mut meta = String::<48>::new();
    let _ = write!(
        meta,
        "id {:02X} st {:02X}",
        state.chip_id, state.status
    );
    let _ = Text::new(&meta, Point::new(2, 10), dim_style).draw(canvas);

    draw_axes_f32(
        canvas,
        "ACC",
        state.filtered.accel,
        Point::new(2, 28),
        body_style,
    );
    draw_axes_f32(
        canvas,
        "GYR",
        state.filtered.gyro,
        Point::new(2, 44),
        body_style,
    );

    let mut raw_line = String::<48>::new();
    let _ = write!(
        raw_line,
        "raw {:>5} {:>5}",
        state.raw.accel.x, state.raw.accel.y
    );
    let _ = Text::new(&raw_line, Point::new(2, 62), dim_style).draw(canvas);

    let mut temp = String::<32>::new();
    let _ = write!(temp, "Temp {:>5.1}C", state.filtered.temperature_c);
    let _ = Text::new(&temp, Point::new(2, 78), body_style).draw(canvas);

    if !state.ok {
        let _ = Text::new("IMU read stalled", Point::new(104, 78), warn_style).draw(canvas);
    }
}

fn draw_axes_f32<D>(
    display: &mut D,
    label: &str,
    axis: Axis3f,
    origin: Point,
    style: MonoTextStyle<'_, Rgb565>,
)
where
    D: DrawTarget<Color = Rgb565>,
{
    let mut line = String::<48>::new();
    let _ = write!(
        line,
        "{} {:>4.0} {:>4.0} {:>4.0}",
        label, axis.x, axis.y, axis.z
    );
    let _ = Text::new(&line, origin, style).draw(display);
}

fn draw_ball_region(canvas: &mut FrameBuffer<'_>, sample: FilteredSample) {
    let _ = canvas.clear(PANEL_BG);

    Circle::new(Point::new(6, 6), 52)
        .into_styled(PrimitiveStyle::with_stroke(Rgb565::new(10, 26, 31), 2))
        .draw(canvas)
        .ok();

    let center = Point::new(32, 32);
    let ball_style = PrimitiveStyleBuilder::new()
        .stroke_color(Rgb565::new(31, 48, 8))
        .stroke_width(2)
        .fill_color(Rgb565::new(26, 12, 2))
        .build();

    let offset_x = ((sample.accel.x as i32) / 512).clamp(-18, 18);
    let offset_y = (-(sample.accel.y as i32) / 512).clamp(-18, 18);
    let ball_center = Point::new(center.x + offset_x, center.y + offset_y);

    Circle::new(Point::new(ball_center.x - 7, ball_center.y - 7), 14)
        .into_styled(ball_style)
        .draw(canvas)
        .ok();
}
