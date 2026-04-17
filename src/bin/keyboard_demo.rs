#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

use core::fmt::Write;

use cardputer_rs::{
    board::pins,
    init_logging,
    keyboard::{Key, KeyEvent, ModifierState, SpecialKey, Tca8418Keyboard},
};
use display_interface_spi::SPIInterface;
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_10X20, ascii::FONT_6X10},
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{Line, PrimitiveStyle, PrimitiveStyleBuilder, Rectangle},
    text::Text,
};
use embedded_hal_bus::spi::ExclusiveDevice;
use esp_backtrace as _;
use esp_hal::{
    Blocking,
    clock::CpuClock,
    delay::Delay,
    gpio::{Level, Output, OutputConfig},
    i2c::master::{Config as I2cConfig, I2c},
    spi::{
        Mode,
        master::{Config as SpiConfig, Spi},
    },
    time::Rate,
    timer::timg::TimerGroup,
};
use heapless::{String, Vec};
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
const MAX_LINE_LEN: usize = 32;
const MAX_HISTORY: usize = 6;

esp_bootloader_esp_idf::esp_app_desc!();

struct DemoState {
    current_line: String<MAX_LINE_LEN>,
    history: Vec<String<MAX_LINE_LEN>, MAX_HISTORY>,
    last_event: String<48>,
    modifiers: ModifierState,
}

impl DemoState {
    fn new() -> Self {
        let mut state = Self {
            current_line: String::new(),
            history: Vec::new(),
            last_event: String::new(),
            modifiers: ModifierState::default(),
        };
        let mut ready = String::<MAX_LINE_LEN>::new();
        let _ = ready.push_str("Keyboard ready");
        state
            .history
            .push(ready)
            .expect("history capacity fits");
        state
    }

    fn apply_event(&mut self, event: KeyEvent) {
        self.modifiers = event_modifiers(event, self.modifiers);
        self.last_event.clear();

        let action = if event.pressed { "down" } else { "up" };
        match event.key {
            Key::Char(ch) => {
                let _ = write!(
                    self.last_event,
                    "{} '{}' r{} c{}",
                    action, ch, event.position.row, event.position.col
                );

                if event.pressed {
                    self.push_char(ch);
                }
            }
            Key::Special(special) => {
                let _ = write!(
                    self.last_event,
                    "{} {:?} r{} c{}",
                    action, special, event.position.row, event.position.col
                );

                if event.pressed {
                    self.handle_special(special);
                }
            }
        }
    }

    fn push_char(&mut self, ch: char) {
        if self.current_line.len() < self.current_line.capacity() {
            let _ = self.current_line.push(ch);
            return;
        }

        self.commit_current_line();
        let _ = self.current_line.push(ch);
    }

    fn handle_special(&mut self, special: SpecialKey) {
        match special {
            SpecialKey::Backspace => {
                self.current_line.pop();
            }
            SpecialKey::Enter => {
                self.commit_current_line();
            }
            SpecialKey::Tab => {
                for _ in 0..4 {
                    self.push_char(' ');
                }
            }
            SpecialKey::Esc => self.push_status("Esc"),
            SpecialKey::Up => self.push_status("Up"),
            SpecialKey::Down => self.push_status("Down"),
            SpecialKey::Left => self.push_status("Left"),
            SpecialKey::Right => self.push_status("Right"),
            SpecialKey::Fn => self.push_status("Fn"),
            SpecialKey::Shift => self.push_status("Shift"),
            SpecialKey::Ctrl => self.push_status("Ctrl"),
            SpecialKey::Alt => self.push_status("Alt"),
            SpecialKey::Opt => self.push_status("Opt"),
        }
    }

    fn commit_current_line(&mut self) {
        if self.current_line.is_empty() {
            self.push_status("Enter");
            return;
        }

        if self.history.len() == self.history.capacity() {
            self.history.remove(0);
        }

        self.history
            .push(self.current_line.clone())
            .expect("history capacity is enforced");
        self.current_line.clear();
    }

    fn push_status(&mut self, text: &str) {
        if self.history.len() == self.history.capacity() {
            self.history.remove(0);
        }

        let mut line = String::<MAX_LINE_LEN>::new();
        let _ = write!(line, "[{}]", text);
        self.history.push(line).expect("history capacity is enforced");
    }
}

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
    let _backlight = Output::new(
        peripherals.GPIO38,
        Level::High,
        OutputConfig::default(),
    );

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

    let i2c_config = I2cConfig::default().with_frequency(Rate::from_khz(100));
    let i2c = I2c::new(peripherals.I2C0, i2c_config)
        .expect("failed to create I2C0")
        .with_sda(peripherals.GPIO8)
        .with_scl(peripherals.GPIO9);
    let mut keyboard = Tca8418Keyboard::new(i2c);
    keyboard.init().expect("failed to init TCA8418 keyboard");

    info!(
        "keyboard demo ready, lcd(bl={} rst={} dc={} mosi={} sck={} cs={}) i2c(sda={} scl={}) int={}",
        pins::LCD_BACKLIGHT,
        pins::LCD_RESET,
        pins::LCD_RS,
        pins::LCD_MOSI,
        pins::LCD_SCK,
        pins::LCD_CS,
        pins::I2C_SDA,
        pins::I2C_SCL,
        pins::KEYBOARD_INT
    );

    let mut state = DemoState::new();
    draw_ui(&mut display, &state).expect("failed to draw keyboard UI");

    loop {
        while let Some(event) = keyboard.poll_event().expect("keyboard poll failed") {
            state.apply_event(event);
            draw_ui(&mut display, &state).expect("failed to redraw keyboard UI");
        }

        Timer::after(Duration::from_millis(15)).await;
    }
}

fn event_modifiers(event: KeyEvent, mut modifiers: ModifierState) -> ModifierState {
    if let Key::Special(special) = event.key {
        let active = event.pressed;
        match special {
            SpecialKey::Fn => modifiers.fn_key = active,
            SpecialKey::Shift => modifiers.shift = active,
            SpecialKey::Ctrl => modifiers.ctrl = active,
            SpecialKey::Alt => modifiers.alt = active,
            SpecialKey::Opt => modifiers.opt = active,
            _ => {}
        }
    }

    modifiers
}

fn draw_ui<D>(display: &mut D, state: &DemoState) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let title_style = MonoTextStyle::new(&FONT_10X20, Rgb565::WHITE);
    let body_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(24, 52, 31));
    let status_style = MonoTextStyle::new(&FONT_6X10, Rgb565::CYAN);
    let input_style = MonoTextStyle::new(&FONT_6X10, Rgb565::YELLOW);

    let frame_style = PrimitiveStyleBuilder::new()
        .stroke_color(Rgb565::new(12, 40, 30))
        .stroke_width(2)
        .fill_color(Rgb565::new(1, 6, 8))
        .build();

    display.clear(Rgb565::BLACK)?;

    Rectangle::new(Point::new(8, 8), Size::new(224, 119))
        .into_styled(frame_style)
        .draw(display)?;

    Rectangle::new(Point::new(12, 16), Size::new(6, 96))
        .into_styled(PrimitiveStyle::with_fill(Rgb565::GREEN))
        .draw(display)?;

    Text::new("Keyboard Demo", Point::new(24, 32), title_style).draw(display)?;

    let mut modifier_line = String::<48>::new();
    let _ = write!(
        modifier_line,
        "fn:{} sh:{} ct:{} al:{} op:{}",
        flag(state.modifiers.fn_key),
        flag(state.modifiers.shift),
        flag(state.modifiers.ctrl),
        flag(state.modifiers.alt),
        flag(state.modifiers.opt)
    );
    Text::new(&modifier_line, Point::new(24, 48), status_style).draw(display)?;

    Text::new(&state.last_event, Point::new(24, 62), body_style).draw(display)?;

    Line::new(Point::new(18, 72), Point::new(220, 72))
        .into_styled(PrimitiveStyle::with_stroke(Rgb565::MAGENTA, 1))
        .draw(display)?;

    let history_start = state.history.len().saturating_sub(4);
    for (index, line) in state.history[history_start..].iter().enumerate() {
        let y = 88 + index as i32 * 11;
        Text::new(line, Point::new(24, y), body_style).draw(display)?;
    }

    Rectangle::new(Point::new(20, 114), Size::new(200, 10))
        .into_styled(PrimitiveStyle::with_stroke(Rgb565::YELLOW, 1))
        .draw(display)?;
    Text::new(&state.current_line, Point::new(24, 122), input_style).draw(display)?;

    Ok(())
}

fn flag(value: bool) -> char {
    if value { '1' } else { '0' }
}
