#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

extern crate alloc;

use alloc::{format, string::String as AllocString};
use core::{
    fmt::Write,
    sync::atomic::{AtomicU32, Ordering},
};

use cardputer_rs::{
    board::pins,
    display::{LCD_OFFSET_X, LCD_OFFSET_Y, build_cardputer_display},
    init_logging,
    keyboard::{Key, KeyEvent, SpecialKey, Tca8418Keyboard},
};
use embassy_executor::Spawner;
use embassy_net::{Runner, Stack, StackResources, tcp::TcpSocket};
use embassy_time::{Duration, Timer};
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_6X10},
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{PrimitiveStyle, Rectangle},
    text::Text,
};
use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock,
    delay::Delay,
    gpio::{Level, Output, OutputConfig},
    i2c::master::{Config as I2cConfig, I2c},
    interrupt::software::SoftwareInterruptControl,
    rng::Rng,
    spi::{
        Mode,
        master::{Config as SpiConfig, Spi},
    },
    time::Rate,
    timer::timg::TimerGroup,
};
use esp_radio::wifi::{
    self, AuthenticationMethod, Config as WifiConfig, Interface, WifiController, sta::StationConfig,
};
use heapless::{String, Vec};
use log::{info, warn};
use static_cell::StaticCell;

esp_bootloader_esp_idf::esp_app_desc!();

macro_rules! mk_static {
    ($t:ty, $val:expr) => {{
        static CELL: StaticCell<$t> = StaticCell::new();
        CELL.init($val)
    }};
}

const WIFI_SSID: Option<&str> = option_env!("WIFI_SSID");
const WIFI_PASS: Option<&str> = option_env!("WIFI_PASS");
const TELNET_PORT: u16 = 23;
const MAX_COLS: usize = 31;
const MAX_LINES: usize = 7;
const MAX_INPUT: usize = 40;

static LAST_IP: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Eq, PartialEq)]
enum LinkState {
    Booting,
    Connecting,
    Listening,
    Connected,
    Disconnected,
}

struct TerminalState {
    title: &'static str,
    link_state: LinkState,
    ssid: String<24>,
    ip: String<16>,
    peer: String<31>,
    input: String<MAX_INPUT>,
    lines: Vec<String<MAX_COLS>, MAX_LINES>,
    rx_bytes: u32,
    tx_bytes: u32,
    telnet_state: u8,
    telnet_cmd: u8,
    caps_lock: bool,
    shift_pressed: bool,
    shift_modified_input: bool,
}

enum InputAction {
    Send(String<MAX_INPUT>),
    Close,
}

impl TerminalState {
    fn new(ssid: &str) -> Self {
        let mut state = Self {
            title: "WiFi Terminal",
            link_state: LinkState::Booting,
            ssid: truncate::<24>(ssid),
            ip: String::new(),
            peer: String::new(),
            input: String::new(),
            lines: Vec::new(),
            rx_bytes: 0,
            tx_bytes: 0,
            telnet_state: 0,
            telnet_cmd: 0,
            caps_lock: false,
            shift_pressed: false,
            shift_modified_input: false,
        };
        state.push_system("Booting");
        state
    }

    fn set_ip(&mut self, ip: &str) {
        self.ip.clear();
        let _ = self.ip.push_str(ip);
    }

    fn set_peer(&mut self, peer: &str) {
        self.peer.clear();
        let _ = self.peer.push_str(peer);
    }

    fn clear_peer(&mut self) {
        self.peer.clear();
    }

    fn push_system(&mut self, text: &str) {
        let mut line = String::<MAX_COLS>::new();
        let _ = write!(line, "[{}]", truncate_view(text, MAX_COLS - 2));
        self.push_line(line);
    }

    fn push_local(&mut self, text: &str) {
        let mut line = String::<MAX_COLS>::new();
        let _ = write!(line, "> {}", truncate_view(text, MAX_COLS - 2));
        self.push_line(line);
    }

    fn push_line(&mut self, line: String<MAX_COLS>) {
        if self.lines.len() == self.lines.capacity() {
            self.lines.remove(0);
        }
        let _ = self.lines.push(line);
    }

    fn new_line(&mut self) {
        self.push_line(String::new());
    }

    fn append_remote_char(&mut self, ch: char) {
        if self.lines.is_empty() {
            self.new_line();
        }

        if let Some(last) = self.lines.last_mut() {
            if last.len() >= MAX_COLS {
                self.new_line();
                if let Some(next) = self.lines.last_mut() {
                    let _ = next.push(ch);
                }
            } else {
                let _ = last.push(ch);
            }
        }
    }

    fn apply_remote_byte(&mut self, byte: u8) {
        match byte {
            b'\r' => {}
            b'\n' => self.new_line(),
            8 | 127 => {
                if self.lines.is_empty() {
                    return;
                }
                if let Some(last) = self.lines.last_mut() {
                    last.pop();
                }
            }
            b'\t' => {
                for _ in 0..4 {
                    self.append_remote_char(' ');
                }
            }
            _ if byte.is_ascii_graphic() || byte == b' ' => self.append_remote_char(byte as char),
            _ => {}
        }
    }

    fn apply_key_event(&mut self, event: KeyEvent) -> Option<InputAction> {
        if matches!(event.key, Key::Special(SpecialKey::Shift)) {
            return self.apply_shift_event(event.pressed);
        }

        if !event.pressed {
            return None;
        }

        if self.shift_pressed {
            self.shift_modified_input = true;
        }

        match event.key {
            Key::Char(ch) => {
                if self.input.len() < self.input.capacity() {
                    let _ = self.input.push(self.apply_caps_lock(ch));
                }
                None
            }
            Key::Special(SpecialKey::Backspace) => {
                self.input.pop();
                None
            }
            Key::Special(SpecialKey::Tab) => {
                for _ in 0..4 {
                    if self.input.len() < self.input.capacity() {
                        let _ = self.input.push(' ');
                    }
                }
                None
            }
            Key::Special(SpecialKey::Enter) => self.submit_input(),
            Key::Special(SpecialKey::Esc) => {
                self.input.clear();
                self.push_system("Input cleared");
                None
            }
            _ => None,
        }
    }

    fn apply_shift_event(&mut self, pressed: bool) -> Option<InputAction> {
        if pressed {
            self.shift_pressed = true;
            self.shift_modified_input = false;
            return None;
        }

        if self.shift_pressed && !self.shift_modified_input {
            self.caps_lock = !self.caps_lock;
            if self.caps_lock {
                self.push_system("Caps lock on");
            } else {
                self.push_system("Caps lock off");
            }
        }

        self.shift_pressed = false;
        self.shift_modified_input = false;
        None
    }

    fn apply_caps_lock(&self, ch: char) -> char {
        if self.caps_lock && ch.is_ascii_alphabetic() {
            if ch.is_ascii_lowercase() {
                ch.to_ascii_uppercase()
            } else {
                ch.to_ascii_lowercase()
            }
        } else {
            ch
        }
    }

    fn submit_input(&mut self) -> Option<InputAction> {
        let command = self.input.clone();
        self.input.clear();

        if command.is_empty() {
            return None;
        }

        if command.as_str().starts_with('/') {
            return self.handle_local_command(command);
        }

        self.push_local(command.as_str());
        Some(InputAction::Send(command))
    }

    fn handle_local_command(&mut self, command: String<MAX_INPUT>) -> Option<InputAction> {
        match command.as_str() {
            "/help" => {
                self.push_system("/help /clear /status /close");
                None
            }
            "/clear" => {
                self.lines.clear();
                self.push_system("Screen cleared");
                None
            }
            "/status" => {
                let mut line = String::<MAX_COLS>::new();
                let _ = write!(
                    line,
                    "ip:{} rx:{} tx:{}",
                    empty_dash(self.ip.as_str()),
                    self.rx_bytes,
                    self.tx_bytes
                );
                self.push_line(line);
                None
            }
            "/close" => {
                self.push_system("Closing peer");
                Some(InputAction::Close)
            }
            _ => {
                self.push_system("Unknown local command");
                None
            }
        }
    }

    fn status_line(&self) -> String<32> {
        let mut line = String::<32>::new();
        let state = match self.link_state {
            LinkState::Booting => "BOOT",
            LinkState::Connecting => "WIFI",
            LinkState::Listening => "LISTEN",
            LinkState::Connected => "CLIENT",
            LinkState::Disconnected => "DOWN",
        };
        let caps = if self.caps_lock { " CAP" } else { "" };
        let _ = write!(
            line,
            "{}{} RX:{} TX:{}",
            state, caps, self.rx_bytes, self.tx_bytes
        );
        line
    }

    fn net_line(&self) -> String<32> {
        let mut line = String::<32>::new();
        if self.link_state == LinkState::Connected {
            let _ = write!(
                line,
                "{} {}",
                truncate_view(self.ip.as_str(), 15),
                truncate_view(self.peer.as_str(), 15)
            );
        } else {
            let _ = write!(
                line,
                "{} {}:{}",
                truncate_view(self.ssid.as_str(), 12),
                truncate_view(self.ip.as_str(), 15),
                TELNET_PORT
            );
        }
        line
    }

    fn input_line(&self) -> String<32> {
        let mut line = String::<32>::new();
        let _ = write!(line, "> {}", truncate_view(self.input.as_str(), 29));
        line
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

    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 64 * 1024);
    esp_alloc::heap_allocator!(size: 32 * 1024);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    let sw_int = SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    esp_rtos::start(timg0.timer0, sw_int.software_interrupt0);

    let _backlight = Output::new(peripherals.GPIO38, Level::High, OutputConfig::default());
    let rst = Output::new(peripherals.GPIO33, Level::High, OutputConfig::default());
    let dc = Output::new(peripherals.GPIO34, Level::Low, OutputConfig::default());
    let cs = Output::new(peripherals.GPIO37, Level::Low, OutputConfig::default());

    let spi = Spi::new(
        peripherals.SPI3,
        SpiConfig::default()
            .with_frequency(Rate::from_mhz(40))
            .with_mode(Mode::_0),
    )
    .expect("failed to create SPI3")
    .with_sck(peripherals.GPIO36)
    .with_mosi(peripherals.GPIO35);

    let i2c = I2c::new(
        peripherals.I2C0,
        I2cConfig::default().with_frequency(Rate::from_khz(100)),
    )
    .expect("failed to create I2C0")
    .with_sda(peripherals.GPIO8)
    .with_scl(peripherals.GPIO9);
    let mut keyboard = Tca8418Keyboard::new(i2c);
    keyboard.init().expect("failed to init keyboard");

    let mut delay = Delay::new();
    let mut display_buf = [0u8; 512];
    let mut display = build_cardputer_display(spi, dc, cs, rst, &mut display_buf, &mut delay)
        .expect("failed to init shared Cardputer display");

    info!(
        "wifi terminal demo init done, lcd(bl={} rst={} dc={} mosi={} sck={} cs={}) i2c(sda={} scl={}) int={} offset=({}, {})",
        pins::LCD_BACKLIGHT,
        pins::LCD_RESET,
        pins::LCD_RS,
        pins::LCD_MOSI,
        pins::LCD_SCK,
        pins::LCD_CS,
        pins::I2C_SDA,
        pins::I2C_SCL,
        pins::KEYBOARD_INT,
        LCD_OFFSET_X,
        LCD_OFFSET_Y
    );

    let (ssid, pass) = match (WIFI_SSID, WIFI_PASS) {
        (Some(ssid), Some(pass)) if !ssid.is_empty() => (ssid, pass),
        _ => ("<missing>", ""),
    };
    let mut term = TerminalState::new(ssid);
    draw_ui(&mut display, &term).expect("failed to draw boot UI");

    if WIFI_SSID.is_none() || WIFI_PASS.is_none() {
        term.link_state = LinkState::Disconnected;
        term.push_system("Set WIFI_SSID/WIFI_PASS");
        draw_ui(&mut display, &term).expect("failed to draw creds UI");
        loop {
            Timer::after(Duration::from_secs(1)).await;
        }
    }

    let (mut controller, interfaces) =
        wifi::new(peripherals.WIFI, Default::default()).expect("failed to init wifi controller");

    let rng = Rng::new();
    let seed = (rng.random() as u64) << 32 | rng.random() as u64;
    let resources = mk_static!(StackResources<4>, StackResources::<4>::new());
    let (stack, runner) = embassy_net::new(
        interfaces.station,
        embassy_net::Config::dhcpv4(Default::default()),
        resources,
        seed,
    );
    spawner.spawn(net_task(runner)).unwrap();

    let mut station_config = StationConfig::default()
        .with_ssid(AllocString::from(ssid))
        .with_password(AllocString::from(pass));
    if pass.is_empty() {
        station_config = station_config.with_auth_method(AuthenticationMethod::None);
    }
    controller
        .set_config(&WifiConfig::Station(station_config))
        .expect("failed to set wifi station config");

    term.link_state = LinkState::Connecting;
    term.push_system("Starting WiFi");
    draw_ui(&mut display, &term).expect("failed to draw start UI");
    controller
        .start_async()
        .await
        .expect("failed to start wifi");

    term.push_system("Connecting...");
    draw_ui(&mut display, &term).expect("failed to draw connect UI");

    loop {
        match controller.connect_async().await {
            Ok(_) => {
                stack.wait_config_up().await;
                let ip = current_ip_str_from_stack(&stack);
                term.set_ip(&ip);
                LAST_IP.store(ip_to_u32(&ip), Ordering::Relaxed);
                term.link_state = LinkState::Listening;
                term.push_system("DHCP ready");
                term.push_system("Waiting for telnet client");
                draw_ui(&mut display, &term).expect("failed to draw listening UI");

                if let Err(err) = run_terminal_session(
                    &stack,
                    &mut controller,
                    &mut keyboard,
                    &mut display,
                    &mut term,
                )
                .await
                {
                    warn!("terminal session exited: {err}");
                    term.link_state = LinkState::Disconnected;
                    term.push_system(err.as_str());
                    draw_ui(&mut display, &term).expect("failed to draw error UI");
                    Timer::after(Duration::from_secs(2)).await;
                }
            }
            Err(err) => {
                term.link_state = LinkState::Disconnected;
                term.push_system("WiFi connect failed");
                let mut line = String::<MAX_COLS>::new();
                let _ = write!(line, "{err:?}");
                term.push_line(line);
                draw_ui(&mut display, &term).expect("failed to draw failure UI");
                Timer::after(Duration::from_secs(2)).await;
                term.link_state = LinkState::Connecting;
            }
        }
    }
}

#[embassy_executor::task]
async fn net_task(mut runner: Runner<'static, Interface<'static>>) {
    runner.run().await
}

async fn run_terminal_session<D>(
    stack: &Stack<'static>,
    controller: &mut WifiController<'static>,
    keyboard: &mut Tca8418Keyboard<impl embedded_hal::i2c::I2c>,
    display: &mut D,
    term: &mut TerminalState,
) -> Result<(), AllocString>
where
    D: DrawTarget<Color = Rgb565>,
{
    let mut rx_buffer = [0u8; 1024];
    let mut tx_buffer = [0u8; 1024];
    let mut socket = TcpSocket::new(*stack, &mut rx_buffer, &mut tx_buffer);
    socket.set_timeout(Some(Duration::from_secs(300)));
    socket.set_keep_alive(Some(Duration::from_secs(60)));
    socket.set_nagle_enabled(false);

    loop {
        if !matches!(controller.is_connected(), Ok(true)) {
            return Err(AllocString::from("WiFi link down"));
        }

        term.link_state = LinkState::Listening;
        term.clear_peer();
        draw_ui(display, term).map_err(|_| AllocString::from("display update failed"))?;
        socket
            .accept(TELNET_PORT)
            .await
            .map_err(|err| format!("accept {err:?}"))?;

        let peer = socket
            .remote_endpoint()
            .map(format_endpoint)
            .unwrap_or_else(|| AllocString::from("unknown"));
        term.set_peer(&peer);
        term.link_state = LinkState::Connected;
        term.push_system("Client connected");
        draw_ui(display, term).map_err(|_| AllocString::from("display update failed"))?;

        write_all(
            &mut socket,
            b"\r\nCardputer network terminal\r\n/help /clear /status /close are local commands\r\n",
        )
        .await
        .map_err(|err| format!("banner {err:?}"))?;

        let mut read_buf = [0u8; 128];

        loop {
            let mut dirty = false;

            while let Some(event) = keyboard
                .poll_event()
                .map_err(|_| AllocString::from("keyboard poll failed"))?
            {
                if let Some(action) = term.apply_key_event(event) {
                    match action {
                        InputAction::Send(line) => {
                            let payload = format!("{}\r\n", line.as_str());
                            write_all(&mut socket, payload.as_bytes())
                                .await
                                .map_err(|err| format!("send {err:?}"))?;
                            term.tx_bytes = term.tx_bytes.saturating_add(payload.len() as u32);
                        }
                        InputAction::Close => {
                            socket.close();
                            let _ = socket.flush().await;
                            term.link_state = LinkState::Listening;
                            term.push_system("Peer closed");
                            break;
                        }
                    }
                    dirty = true;
                } else if event.pressed {
                    dirty = true;
                }
            }

            if !socket.may_recv() && !socket.may_send() {
                term.link_state = LinkState::Listening;
                term.push_system("Client disconnected");
                term.clear_peer();
                break;
            }

            if socket.can_recv() {
                let n = socket
                    .read(&mut read_buf)
                    .await
                    .map_err(|err| format!("read {err:?}"))?;
                if n == 0 {
                    term.link_state = LinkState::Listening;
                    term.push_system("Peer closed");
                    term.clear_peer();
                    break;
                }
                term.rx_bytes = term.rx_bytes.saturating_add(n as u32);
                for &byte in &read_buf[..n] {
                    if let Some(data) = handle_telnet_byte(&mut socket, term, byte)
                        .await
                        .map_err(|err| format!("telnet {err:?}"))?
                    {
                        term.apply_remote_byte(data);
                        dirty = true;
                    }
                }
            }

            if dirty {
                draw_ui(display, term).map_err(|_| AllocString::from("display update failed"))?;
            }

            Timer::after(Duration::from_millis(15)).await;
        }
    }
}

async fn handle_telnet_byte(
    socket: &mut TcpSocket<'_>,
    term: &mut TerminalState,
    byte: u8,
) -> Result<Option<u8>, embassy_net::tcp::Error> {
    match term.telnet_state {
        0 => {
            if byte == 255 {
                term.telnet_state = 1;
                Ok(None)
            } else {
                Ok(Some(byte))
            }
        }
        1 => {
            term.telnet_cmd = byte;
            term.telnet_state = 2;
            Ok(None)
        }
        _ => {
            term.telnet_state = 0;
            let reply = match term.telnet_cmd {
                251 | 252 => [255, 254, byte],
                253 | 254 => [255, 252, byte],
                _ => [255, 254, byte],
            };
            write_all(socket, &reply).await?;
            Ok(None)
        }
    }
}

async fn write_all(
    socket: &mut TcpSocket<'_>,
    mut buf: &[u8],
) -> Result<(), embassy_net::tcp::Error> {
    while !buf.is_empty() {
        let written = socket.write(buf).await?;
        if written == 0 {
            break;
        }
        buf = &buf[written..];
    }
    socket.flush().await
}

fn current_ip_str_from_stack(stack: &Stack<'_>) -> AllocString {
    if let Some(cfg) = stack.config_v4() {
        let o = cfg.address.address().octets();
        format!("{}.{}.{}.{}", o[0], o[1], o[2], o[3])
    } else {
        AllocString::from("no IP")
    }
}

fn ip_to_u32(ip: &str) -> u32 {
    let mut parts = [0u8; 4];
    let mut idx = 0usize;
    for part in ip.split('.') {
        if idx >= 4 {
            return 0;
        }
        if let Ok(value) = part.parse::<u8>() {
            parts[idx] = value;
            idx += 1;
        } else {
            return 0;
        }
    }
    if idx == 4 {
        u32::from_be_bytes(parts)
    } else {
        0
    }
}

fn format_endpoint(endpoint: embassy_net::IpEndpoint) -> AllocString {
    let embassy_net::IpAddress::Ipv4(ip) = endpoint.addr;
    let o = ip.octets();
    format!("{}.{}.{}.{}:{}", o[0], o[1], o[2], o[3], endpoint.port)
}

fn draw_ui<D>(display: &mut D, term: &TerminalState) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let title_style = MonoTextStyle::new(&FONT_6X10, Rgb565::BLACK);
    let header_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(18, 63, 12));
    let text_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(14, 48, 8));
    let input_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(28, 63, 18));

    let header_fill = PrimitiveStyle::with_fill(Rgb565::new(6, 20, 4));
    let body_fill = PrimitiveStyle::with_fill(Rgb565::BLACK);
    let input_fill = PrimitiveStyle::with_fill(Rgb565::new(2, 8, 2));

    display.clear(Rgb565::BLACK)?;

    Rectangle::new(Point::new(0, 0), Size::new(240, 20))
        .into_styled(header_fill)
        .draw(display)?;
    Rectangle::new(Point::new(0, 20), Size::new(240, 102))
        .into_styled(body_fill)
        .draw(display)?;
    Rectangle::new(Point::new(0, 124), Size::new(240, 10))
        .into_styled(input_fill)
        .draw(display)?;

    Text::new(term.title, Point::new(4, 8), title_style).draw(display)?;
    Text::new(&term.status_line(), Point::new(84, 8), header_style).draw(display)?;
    Text::new(&term.net_line(), Point::new(4, 18), text_style).draw(display)?;

    for (index, line) in term.lines.iter().enumerate() {
        let y = 36 + index as i32 * 12;
        Text::new(line, Point::new(6, y), text_style).draw(display)?;
    }

    Text::new(&term.input_line(), Point::new(4, 131), input_style).draw(display)?;

    Ok(())
}

fn truncate<const N: usize>(text: &str) -> String<N> {
    let mut out = String::<N>::new();
    let _ = out.push_str(truncate_view(text, N));
    out
}

fn truncate_view(text: &str, max_len: usize) -> &str {
    if text.len() <= max_len {
        return text;
    }

    let mut end = 0usize;
    for (idx, _) in text.char_indices() {
        if idx <= max_len {
            end = idx;
        } else {
            break;
        }
    }
    if end == 0 { "" } else { &text[..end] }
}

fn empty_dash(text: &str) -> &str {
    if text.is_empty() { "-" } else { text }
}
