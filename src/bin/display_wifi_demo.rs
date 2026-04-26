#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

extern crate alloc;

use alloc::{format, string::String};
use cardputer_rs::{
    board::pins,
    display::{LCD_OFFSET_X, LCD_OFFSET_Y, build_cardputer_display},
    init_logging,
};
use core::sync::atomic::{AtomicI8, AtomicU8, AtomicU32, Ordering};
use embassy_executor::Spawner;
use embassy_net::{Runner, StackResources};
use embassy_time::{Duration, Timer};
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_6X10, ascii::FONT_10X20},
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{PrimitiveStyleBuilder, Rectangle},
    text::Text,
};
use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock,
    delay::Delay,
    gpio::{Level, Output, OutputConfig},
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

const UNKNOWN_U8: u8 = u8::MAX;
const UNKNOWN_I8: i8 = i8::MIN;

static LAST_CHANNEL: AtomicU8 = AtomicU8::new(UNKNOWN_U8);
static LAST_AUTHMODE: AtomicU32 = AtomicU32::new(0);
static LAST_DISCONNECT_REASON: AtomicU8 = AtomicU8::new(UNKNOWN_U8);
static LAST_DISCONNECT_RSSI: AtomicI8 = AtomicI8::new(UNKNOWN_I8);
// Packed IPv4 bytes (network order); 0 = no address yet.
static LAST_IP: AtomicU32 = AtomicU32::new(0);

#[derive(Clone)]
struct UiState {
    title: &'static str,
    status: String,
    ssid: String,
    ip: String,
    footer: String,
    accent: Rgb565,
}

impl UiState {
    fn new(
        title: &'static str,
        status: impl Into<String>,
        ssid: impl Into<String>,
        ip: impl Into<String>,
        footer: impl Into<String>,
        accent: Rgb565,
    ) -> Self {
        Self {
            title,
            status: status.into(),
            ssid: ssid.into(),
            ip: ip.into(),
            footer: footer.into(),
            accent,
        }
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

    let mut delay = Delay::new();
    let mut display_buf = [0u8; 512];
    let mut display = build_cardputer_display(spi, dc, cs, rst, &mut display_buf, &mut delay)
        .expect("failed to init shared Cardputer display");

    info!(
        "display wifi demo init done, pins: bl={} rst={} dc={} mosi={} sck={} cs={}, offset=({}, {})",
        pins::LCD_BACKLIGHT,
        pins::LCD_RESET,
        pins::LCD_RS,
        pins::LCD_MOSI,
        pins::LCD_SCK,
        pins::LCD_CS,
        LCD_OFFSET_X,
        LCD_OFFSET_Y
    );

    draw_ui(
        &mut display,
        &UiState::new(
            "Display + WiFi",
            "Booting",
            "",
            "",
            "Preparing radio",
            Rgb565::CYAN,
        ),
    )
    .expect("failed to draw boot UI");

    let (mut controller, interfaces) =
        wifi::new(peripherals.WIFI, Default::default()).expect("failed to init wifi controller");

    let (ssid, pass) = match (WIFI_SSID, WIFI_PASS) {
        (Some(ssid), Some(pass)) if !ssid.is_empty() => (ssid, pass),
        _ => {
            warn!("WIFI_SSID/WIFI_PASS missing at build time");
            draw_ui(
                &mut display,
                &UiState::new(
                    "Display + WiFi",
                    "No credentials",
                    "Set WIFI_SSID/WIFI_PASS",
                    "",
                    "Rebuild and flash",
                    Rgb565::YELLOW,
                ),
            )
            .expect("failed to draw missing-credentials UI");

            loop {
                Timer::after(Duration::from_secs(1)).await;
            }
        }
    };

    // Set up embassy-net DHCP stack on the STA interface.
    let rng = Rng::new();
    let seed = (rng.random() as u64) << 32 | rng.random() as u64;
    let net_config = embassy_net::Config::dhcpv4(Default::default());
    let resources = mk_static!(StackResources<3>, StackResources::<3>::new());
    let (stack, runner) = embassy_net::new(interfaces.station, net_config, resources, seed);
    spawner.spawn(net_task(runner)).unwrap();

    let mut station_config = StationConfig::default()
        .with_ssid(String::from(ssid))
        .with_password(String::from(pass));
    if pass.is_empty() {
        station_config = station_config.with_auth_method(AuthenticationMethod::None);
    }

    controller
        .set_config(&WifiConfig::Station(station_config))
        .expect("failed to set wifi station config");

    let masked = mask_password(pass);
    draw_ui(
        &mut display,
        &UiState::new(
            "Display + WiFi",
            "Starting WiFi",
            format!("SSID: {ssid}"),
            "",
            "Waiting for STA start",
            Rgb565::CYAN,
        ),
    )
    .expect("failed to draw start UI");

    controller
        .start_async()
        .await
        .expect("failed to start wifi station");

    draw_ui(
        &mut display,
        &UiState::new(
            "Display + WiFi",
            "Connecting",
            format!("SSID: {ssid}"),
            "",
            format!("PASS: {masked}"),
            Rgb565::new(31, 45, 0),
        ),
    )
    .expect("failed to draw connecting UI");

    loop {
        match controller.connect_async().await {
            Ok(info) => {
                LAST_CHANNEL.store(info.channel, Ordering::Relaxed);
                LAST_AUTHMODE.store(auth_mode_code(info.authmode), Ordering::Relaxed);
                info!("wifi connected to {ssid}, waiting for DHCP...");
                draw_ui(
                    &mut display,
                    &UiState::new(
                        "Display + WiFi",
                        "Connected",
                        format!("SSID: {ssid}"),
                        "Waiting for IP...",
                        connection_footer(&controller),
                        Rgb565::GREEN,
                    ),
                )
                .expect("failed to draw connected UI");

                stack.wait_config_up().await;

                let ip_str = if let Some(cfg) = stack.config_v4() {
                    let ip = cfg.address.address();
                    let o = ip.octets();
                    LAST_IP.store(u32::from_be_bytes(o), Ordering::Relaxed);
                    let gw = cfg
                        .gateway
                        .map(|g| {
                            let go = g.octets();
                            format!("  gw {}.{}.{}.{}", go[0], go[1], go[2], go[3])
                        })
                        .unwrap_or_default();
                    info!("DHCP got IP: {}.{}.{}.{}{gw}", o[0], o[1], o[2], o[3]);
                    format!("{}.{}.{}.{}", o[0], o[1], o[2], o[3])
                } else {
                    String::from("no IP")
                };

                draw_ui(
                    &mut display,
                    &UiState::new(
                        "Display + WiFi",
                        "Connected",
                        format!("SSID: {ssid}"),
                        format!("IP: {ip_str}"),
                        connection_footer(&controller),
                        Rgb565::GREEN,
                    ),
                )
                .expect("failed to draw connected UI");

                loop {
                    Timer::after(Duration::from_secs(5)).await;
                    match controller.is_connected() {
                        Ok(true) => {
                            let ip_str = current_ip_str();
                            draw_ui(
                                &mut display,
                                &UiState::new(
                                    "Display + WiFi",
                                    "Connected",
                                    format!("SSID: {ssid}"),
                                    format!("IP: {ip_str}"),
                                    connection_footer(&controller),
                                    Rgb565::GREEN,
                                ),
                            )
                            .expect("failed to refresh wifi UI");
                        }
                        Ok(false) => {
                            warn!("wifi disconnected");
                            LAST_IP.store(0, Ordering::Relaxed);
                            draw_ui(
                                &mut display,
                                &UiState::new(
                                    "Display + WiFi",
                                    "Link lost",
                                    format!("SSID: {ssid}"),
                                    "",
                                    disconnect_footer(),
                                    Rgb565::YELLOW,
                                ),
                            )
                            .expect("failed to draw disconnect UI");
                            break;
                        }
                        Err(err) => {
                            warn!("wifi state error: {err:?}");
                            LAST_IP.store(0, Ordering::Relaxed);
                            draw_ui(
                                &mut display,
                                &UiState::new(
                                    "Display + WiFi",
                                    "Disconnected",
                                    format!("SSID: {ssid}"),
                                    "",
                                    disconnect_footer(),
                                    Rgb565::YELLOW,
                                ),
                            )
                            .expect("failed to draw disconnect UI");
                            break;
                        }
                    }
                }
            }
            Err(err) => {
                if let wifi::WifiError::Disconnected(info) = err {
                    LAST_DISCONNECT_REASON
                        .store(disconnect_reason_code(info.reason), Ordering::Relaxed);
                    LAST_DISCONNECT_RSSI.store(info.rssi, Ordering::Relaxed);
                }
                warn!("wifi connect failed: {err:?}");
                draw_ui(
                    &mut display,
                    &UiState::new(
                        "Display + WiFi",
                        "Connect failed",
                        format!("SSID: {ssid}"),
                        "",
                        format!("{err:?} {}", disconnect_footer()),
                        Rgb565::RED,
                    ),
                )
                .expect("failed to draw failed UI");

                Timer::after(Duration::from_secs(3)).await;

                draw_ui(
                    &mut display,
                    &UiState::new(
                        "Display + WiFi",
                        "Retrying",
                        format!("SSID: {ssid}"),
                        "",
                        "Waiting 3s",
                        Rgb565::new(31, 45, 0),
                    ),
                )
                .expect("failed to draw retry UI");
            }
        }
    }
}

#[embassy_executor::task]
async fn net_task(mut runner: Runner<'static, Interface<'static>>) {
    runner.run().await
}

fn current_ip_str() -> String {
    let packed = LAST_IP.load(Ordering::Relaxed);
    if packed == 0 {
        return String::from("no IP");
    }
    let o = packed.to_be_bytes();
    format!("{}.{}.{}.{}", o[0], o[1], o[2], o[3])
}

fn mask_password(password: &str) -> String {
    if password.is_empty() {
        return String::from("<open>");
    }

    let visible = password.chars().take(2).count();
    let hidden = password.chars().count().saturating_sub(visible);
    let prefix: String = password.chars().take(2).collect();
    format!("{prefix}{}", "*".repeat(hidden))
}

fn connection_footer(controller: &WifiController<'_>) -> String {
    let rssi = match controller.rssi() {
        Ok(value) => format!("rssi {value}"),
        Err(_) => String::from("rssi ?"),
    };

    let channel = LAST_CHANNEL.load(Ordering::Relaxed);
    let auth = LAST_AUTHMODE.load(Ordering::Relaxed);
    if channel == UNKNOWN_U8 {
        format!("auth {}  {rssi}", auth_mode_label(auth))
    } else {
        format!("ch {channel}  {}  {rssi}", auth_mode_label(auth))
    }
}

fn auth_mode_code(mode: AuthenticationMethod) -> u32 {
    match mode {
        AuthenticationMethod::None => 0,
        AuthenticationMethod::Wep => 1,
        AuthenticationMethod::Wpa => 2,
        AuthenticationMethod::Wpa2Personal => 3,
        AuthenticationMethod::WpaWpa2Personal => 4,
        AuthenticationMethod::Wpa3Personal
        | AuthenticationMethod::Wpa3ExtPsk
        | AuthenticationMethod::Wpa3ExtPskMixed => 6,
        AuthenticationMethod::Wpa2Wpa3Personal => 7,
        _ => 255,
    }
}

fn disconnect_reason_code(reason: wifi::DisconnectReason) -> u8 {
    match reason {
        wifi::DisconnectReason::BeaconTimeout => 200,
        wifi::DisconnectReason::NoAccessPointFound => 201,
        wifi::DisconnectReason::AuthenticationFailed => 202,
        wifi::DisconnectReason::AssociationFailed => 203,
        wifi::DisconnectReason::HandshakeTimeout => 204,
        wifi::DisconnectReason::ConnectionFailed => 205,
        wifi::DisconnectReason::NoAccessPointFoundWithCompatibleSecurity => 210,
        wifi::DisconnectReason::NoAccessPointFoundInAuthmodeThreshold => 211,
        wifi::DisconnectReason::NoAccessPointFoundInRssiThreshold => 212,
        _ => UNKNOWN_U8,
    }
}

fn disconnect_footer() -> String {
    let reason = LAST_DISCONNECT_REASON.load(Ordering::Relaxed);
    let rssi = LAST_DISCONNECT_RSSI.load(Ordering::Relaxed);
    if reason == UNKNOWN_U8 {
        return String::from("reason pending");
    }

    if rssi == UNKNOWN_I8 {
        format!("reason {reason} {}", disconnect_reason_label(reason))
    } else {
        format!(
            "reason {reason} {} rssi {rssi}",
            disconnect_reason_label(reason)
        )
    }
}

fn auth_mode_label(mode: u32) -> &'static str {
    match mode {
        0 => "open",
        1 => "wep",
        2 => "wpa",
        3 => "wpa2",
        4 => "wpa/wpa2",
        6 => "wpa3",
        7 => "wpa2/wpa3",
        _ => "auth?",
    }
}

fn disconnect_reason_label(reason: u8) -> &'static str {
    match reason {
        2 => "auth expire",
        4 => "assoc expire",
        15 => "4way timeout",
        16 => "group key timeout",
        39 => "timeout",
        200 => "beacon timeout",
        201 => "no ap found",
        202 => "auth fail",
        203 => "assoc fail",
        204 => "handshake timeout",
        205 => "connection fail",
        210 => "security mismatch",
        211 => "auth threshold",
        212 => "rssi threshold",
        _ => "wifi event",
    }
}

fn draw_ui<D>(display: &mut D, ui: &UiState) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let title_style = MonoTextStyle::new(&FONT_10X20, Rgb565::WHITE);
    let body_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(22, 52, 31));
    let status_style = MonoTextStyle::new(&FONT_6X10, ui.accent);

    let frame_style = PrimitiveStyleBuilder::new()
        .stroke_color(Rgb565::new(12, 40, 30))
        .stroke_width(2)
        .fill_color(Rgb565::new(1, 6, 8))
        .build();

    let accent_style = PrimitiveStyleBuilder::new()
        .fill_color(ui.accent)
        .stroke_color(ui.accent)
        .stroke_width(1)
        .build();

    display.clear(Rgb565::BLACK)?;

    Rectangle::new(Point::new(8, 8), Size::new(224, 119))
        .into_styled(frame_style)
        .draw(display)?;

    Rectangle::new(Point::new(18, 22), Size::new(8, 80))
        .into_styled(accent_style)
        .draw(display)?;

    Text::new(ui.title, Point::new(34, 30), title_style).draw(display)?;
    Text::new(&ui.status, Point::new(34, 50), status_style).draw(display)?;
    Text::new(&ui.ssid, Point::new(34, 63), body_style).draw(display)?;
    Text::new(&ui.ip, Point::new(34, 76), body_style).draw(display)?;
    Text::new(&ui.footer, Point::new(34, 89), body_style).draw(display)?;
    Text::new("Cardputer station demo", Point::new(34, 118), body_style).draw(display)?;

    Ok(())
}
