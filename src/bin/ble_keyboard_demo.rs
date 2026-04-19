#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

extern crate alloc;

use core::fmt::Write;
use core::ops::Range;

use cardputer_rs::{
    board::{Board, BoardI2c, pins},
    display::build_cardputer_display,
    init_logging,
    keyboard::{Key, KeyEvent, SpecialKey, Tca8418Keyboard},
};
use embassy_executor::Spawner;
use embassy_embedded_hal::adapter::BlockingAsync;
use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_time::{Duration, Timer};
use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_10X20, ascii::FONT_6X10},
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{PrimitiveStyleBuilder, Rectangle},
    text::Text,
};
use esp_backtrace as _;
use esp_radio::ble::controller::BleConnector;
use esp_storage::FlashStorage;
use heapless::String;
use log::{info, warn};
use postcard::{from_bytes, to_slice};
use rand_chacha::ChaCha8Rng;
use rand_core::SeedableRng;
use sequential_storage::{cache::NoCache, map};
use serde::{Deserialize, Serialize};
use trouble_host::prelude::*;

esp_bootloader_esp_idf::esp_app_desc!();

const CONNECTIONS_MAX: usize = 1;
const L2CAP_CHANNELS_MAX: usize = 4;
const PANEL_BG: Rgb565 = Rgb565::new(0, 3, 2);
const DYNAMIC_RECT: Rectangle = Rectangle::new(Point::new(16, 40), Size::new(208, 74));
const DYNAMIC_FB_W: usize = 208;
const DYNAMIC_FB_H: usize = 74;

const MOD_LCTRL: u8 = 0x01;
const MOD_LSHIFT: u8 = 0x02;
const MOD_LALT: u8 = 0x04;
const MOD_LMETA: u8 = 0x08;

static mut DYNAMIC_FB: [Rgb565; DYNAMIC_FB_W * DYNAMIC_FB_H] = [PANEL_BG; DYNAMIC_FB_W * DYNAMIC_FB_H];
const BOND_BUFFER_BYTES: usize = 128;
const BOND_FLASH_KEY: u8 = 1;

static HID_REPORT_MAP: [u8; 67] = [
    0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25,
    0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95,
    0x01, 0x81, 0x03, 0x05, 0x08, 0x19, 0x01, 0x29, 0x05, 0x25, 0x01, 0x75, 0x01, 0x95, 0x05,
    0x91, 0x02, 0x95, 0x03, 0x91, 0x03, 0x05, 0x07, 0x19, 0x00, 0x29, 0xDD, 0x26, 0xFF, 0x00,
    0x75, 0x08, 0x95, 0x06, 0x81, 0x00, 0xC0,
];

#[gatt_service(uuid = service::HUMAN_INTERFACE_DEVICE)]
struct HidService {
    #[characteristic(uuid = "2a4a", read, value = [0x01, 0x01, 0x00, 0x03], permissions(encrypted))]
    hid_info: [u8; 4],
    #[characteristic(uuid = "2a4b", read, value = HID_REPORT_MAP, permissions(encrypted))]
    report_map: [u8; 67],
    #[characteristic(uuid = "2a4c", write_without_response, permissions(encrypted))]
    hid_control_point: u8,
    #[characteristic(uuid = "2a4e", read, write_without_response, value = 1, permissions(encrypted))]
    protocol_mode: u8,
    #[descriptor(uuid = "2908", read = encrypted, value = [0u8, 1u8])]
    #[characteristic(uuid = "2a4d", read, notify, permissions(encrypted))]
    input_keyboard: [u8; 8],
    #[descriptor(uuid = "2908", read = encrypted, value = [0u8, 2u8])]
    #[characteristic(uuid = "2a4d", read, write, write_without_response, permissions(encrypted))]
    output_keyboard: [u8; 1],
}

#[gatt_server(mutex_type = CriticalSectionRawMutex)]
struct Server {
    hid_service: HidService,
}

#[derive(Clone, Serialize, Deserialize)]
struct StoredBondInformation(BondInformation);

#[derive(Clone, Serialize, Deserialize)]
enum StoredBondRecord {
    Empty,
    Bond(StoredBondInformation),
}

type BondFlash = BlockingAsync<FlashStorage<'static>>;

#[derive(Clone, Copy)]
struct UiState {
    connected: bool,
    modifiers: u8,
    status: &'static str,
    last_key: Option<Key>,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            connected: false,
            modifiers: 0,
            status: "Booting",
            last_key: None,
        }
    }
}

#[derive(Default)]
struct HidKeyboardState {
    modifiers: u8,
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
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 64 * 1024);
    esp_alloc::heap_allocator!(size: 32 * 1024);

    let Board {
        mut delay,
        display,
        bt,
        flash,
        i2c,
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
    let mut keyboard = Tca8418Keyboard::new_and_init(i2c).expect("failed to init keyboard");

    draw_static_ui(&mut display).expect("failed to draw BLE keyboard static UI");
    draw_dynamic_ui(&mut display, UiState::default()).expect("failed to draw boot UI");

    let connector = BleConnector::new(bt, Default::default()).expect("failed to init BLE connector");
    let controller: ExternalController<_, 20> = ExternalController::new(connector);
    let mut seed = [0u8; 32];
    let entropy = esp_hal::rng::Rng::new();
    for chunk in seed.chunks_exact_mut(4) {
        chunk.copy_from_slice(&entropy.random().to_le_bytes());
    }
    let mut rng = ChaCha8Rng::from_seed(seed);

    let mut resources: HostResources<_, DefaultPacketPool, CONNECTIONS_MAX, L2CAP_CHANNELS_MAX> =
        HostResources::new();
    let address = Address::random([0xFF, 0x8F, 0x08, 0x05, 0xE4, 0xFF]);
    let stack = trouble_host::new(controller, &mut resources)
        .set_random_address(address)
        .set_random_generator_seed(&mut rng)
        .set_io_capabilities(IoCapabilities::NoInputNoOutput)
        .build();
    let flash_storage = FlashStorage::new(flash);
    let erase_size = <FlashStorage as NorFlash>::ERASE_SIZE as u32;
    let capacity = flash_storage.capacity() as u32;
    let storage_range = (capacity - erase_size * 2)..capacity;
    let mut flash = BlockingAsync::new(flash_storage);
    let mut bond_cache = NoCache::new();
    let mut bond_buffer = [0u8; BOND_BUFFER_BYTES];
    let stored_bond = match map::fetch_item::<u8, &[u8], _>(
        &mut flash,
        storage_range.clone(),
        &mut bond_cache,
        &mut bond_buffer,
        &BOND_FLASH_KEY,
    )
    .await
    {
        Ok(Some(bytes)) => match from_bytes::<StoredBondRecord>(bytes) {
            Ok(StoredBondRecord::Bond(StoredBondInformation(bond))) => {
                info!("restoring stored bond");
                stack.add_bond_information(bond.clone()).expect("failed to restore bond");
                Some(bond)
            }
            Ok(StoredBondRecord::Empty) => None,
            Err(err) => {
                warn!("failed to decode bond store: {:?}", err);
                None
            }
        },
        Ok(None) => None,
        Err(err) => {
            warn!("failed to read bond store: {:?}", err);
            None
        }
    };
    let mut peripheral = stack.peripheral();
    let runner = stack.runner();

    let server = Server::new_with_config(GapConfig::Peripheral(PeripheralConfig {
        name: "Cardputer Adv KB",
        appearance: &appearance::human_interface_device::GENERIC_HUMAN_INTERFACE_DEVICE,
    }))
    .expect("failed to build BLE HID server");

    info!(
        "ble keyboard demo ready, i2c(sda={} scl={}) kb_int={} bt up",
        pins::I2C_SDA,
        pins::I2C_SCL,
        pins::KEYBOARD_INT
    );

    select(
        ble_runner_task(runner),
        app_loop(&mut display, &mut keyboard, &mut peripheral, &server, &mut flash, storage_range, stored_bond),
    )
    .await;

    unreachable!();
}

async fn ble_runner_task<C: Controller, P: PacketPool>(mut runner: Runner<'_, C, P>) -> ! {
    loop {
        runner.run().await.expect("BLE runner failed");
    }
}

async fn app_loop<'a, D, C>(
    display: &mut D,
    keyboard: &mut Tca8418Keyboard<BoardI2c>,
    peripheral: &mut Peripheral<'a, C, DefaultPacketPool>,
    server: &Server<'a>,
    flash: &mut BondFlash,
    storage_range: Range<u32>,
    mut stored_bond: Option<BondInformation>,
) -> !
where
    D: DrawTarget<Color = Rgb565>,
    C: Controller,
{
    let mut cache = NoCache::new();
    let mut bond_buffer = [0u8; BOND_BUFFER_BYTES];

    loop {
        let mut ui = UiState {
            status: "Advertising",
            ..UiState::default()
        };
        let _ = draw_dynamic_ui(display, ui);

        match advertise("Cardputer Adv KB", peripheral, server).await {
            Ok(conn) => {
                conn.raw().set_bondable(true).expect("failed to set bondable");
                ui.connected = true;
                ui.status = "Connected";
                let _ = draw_dynamic_ui(display, ui);
                connection_loop(
                    display,
                    keyboard,
                    server,
                    &conn,
                    flash,
                    storage_range.clone(),
                    &mut cache,
                    &mut bond_buffer,
                    &mut stored_bond,
                    &mut ui,
                )
                .await;
                ui.connected = false;
                ui.status = "Disconnected";
                let _ = draw_dynamic_ui(display, ui);
                Timer::after(Duration::from_millis(350)).await;
            }
            Err(err) => {
                warn!("advertise failed: {:?}", err);
                ui.status = "Adv error";
                let _ = draw_dynamic_ui(display, ui);
                Timer::after(Duration::from_secs(1)).await;
            }
        }
    }
}

async fn connection_loop<D, P>(
    display: &mut D,
    keyboard: &mut Tca8418Keyboard<BoardI2c>,
    server: &Server<'_>,
    conn: &GattConnection<'_, '_, P>,
    flash: &mut BondFlash,
    storage_range: Range<u32>,
    cache: &mut NoCache,
    bond_buffer: &mut [u8],
    stored_bond: &mut Option<BondInformation>,
    ui: &mut UiState,
) where
    D: DrawTarget<Color = Rgb565>,
    P: PacketPool,
{
    let mut hid = HidKeyboardState::default();

    loop {
        match select(conn.next(), Timer::after(Duration::from_millis(12))).await {
            Either::First(event) => match event {
                GattConnectionEvent::Disconnected { reason } => {
                    info!("ble disconnected: {:?}", reason);
                    break;
                }
                GattConnectionEvent::PairingComplete { security_level, bond } => {
                    info!("pairing complete: {:?}", security_level);
                    if let Some(bond) = bond {
                        let record = StoredBondRecord::Bond(StoredBondInformation(bond.clone()));
                        let mut encoded = [0u8; BOND_BUFFER_BYTES];
                        match to_slice(&record, &mut encoded) {
                            Ok(serialized) => {
                                let serialized: &[u8] = serialized;
                                if let Err(err) = map::store_item(
                                    flash,
                                    storage_range.clone(),
                                    cache,
                                    bond_buffer,
                                    &BOND_FLASH_KEY,
                                    &serialized,
                                )
                                .await
                                {
                                    warn!("failed to store bond: {:?}", err);
                                } else {
                                    *stored_bond = Some(bond);
                                    info!("bond information stored");
                                }
                            }
                            Err(err) => warn!("failed to serialize bond: {:?}", err),
                        }
                    }
                    ui.status = "Paired";
                    let _ = draw_dynamic_ui(display, *ui);
                }
                GattConnectionEvent::PairingFailed(err) => {
                    warn!("pairing failed: {:?}", err);
                    if stored_bond.take().is_some() {
                        let record = StoredBondRecord::Empty;
                        let mut encoded = [0u8; BOND_BUFFER_BYTES];
                        match to_slice(&record, &mut encoded) {
                            Ok(serialized) => {
                                let serialized: &[u8] = serialized;
                                if let Err(store_err) = map::store_item(
                                    flash,
                                    storage_range.clone(),
                                    cache,
                                    bond_buffer,
                                    &BOND_FLASH_KEY,
                                    &serialized,
                                )
                                .await
                                {
                                    warn!("failed to clear bond store: {:?}", store_err);
                                } else {
                                    info!("cleared stale bond after pairing failure");
                                }
                            }
                            Err(encode_err) => warn!("failed to serialize empty bond record: {:?}", encode_err),
                        }
                    }
                    ui.status = "Pair failed";
                    let _ = draw_dynamic_ui(display, *ui);
                }
                GattConnectionEvent::Gatt { event } => {
                    let requires_security = match &event {
                        GattEvent::Read(read) => is_hid_handle(server, read.handle()),
                        GattEvent::Write(write) => is_hid_handle(server, write.handle()),
                        _ => false,
                    };
                    let secured = conn.raw().security_level().map(|level| level.encrypted()).unwrap_or(false);

                    let reply = if requires_security && !secured {
                        event.reject(AttErrorCode::INSUFFICIENT_AUTHENTICATION)
                    } else {
                        event.accept()
                    };

                    match reply {
                        Ok(reply) => reply.send().await,
                        Err(err) => warn!("gatt reply failed: {:?}", err),
                    }
                }
                _ => {}
            },
            Either::Second(()) => {
                let mut dirty = false;
                loop {
                    let event = match keyboard.poll_event() {
                        Ok(Some(event)) => event,
                        Ok(None) => break,
                        Err(_) => {
                            ui.status = "Keyboard err";
                            let _ = draw_dynamic_ui(display, *ui);
                            Timer::after(Duration::from_millis(200)).await;
                            break;
                        }
                    };

                    if let Some(next_modifiers) = apply_modifier_event(&mut hid, event) {
                        ui.modifiers = next_modifiers;
                        ui.last_key = Some(event.key);
                        dirty = true;
                        send_hid_report(server, conn, keyboard_report(hid.modifiers, 0)).await;
                        continue;
                    }

                    if !event.pressed {
                        continue;
                    }

                    if let Some((usage, extra_modifiers)) = encode_key(event.key) {
                        ui.last_key = Some(event.key);
                        ui.modifiers = hid.modifiers;
                        dirty = true;
                        send_hid_report(server, conn, keyboard_report(hid.modifiers | extra_modifiers, usage)).await;
                        Timer::after(Duration::from_millis(8)).await;
                        send_hid_report(server, conn, keyboard_report(hid.modifiers, 0)).await;
                    }
                }

                if dirty {
                    let _ = draw_dynamic_ui(display, *ui);
                }
            }
        }
    }
}

fn is_hid_handle(server: &Server<'_>, handle: u16) -> bool {
    [
        server.hid_service.hid_info.handle,
        server.hid_service.report_map.handle,
        server.hid_service.hid_control_point.handle,
        server.hid_service.protocol_mode.handle,
        server.hid_service.input_keyboard.handle,
        server.hid_service.output_keyboard.handle,
    ]
    .contains(&handle)
}

async fn send_hid_report<P: PacketPool>(
    server: &Server<'_>,
    conn: &GattConnection<'_, '_, P>,
    report: [u8; 8],
) {
    if let Err(err) = server.hid_service.input_keyboard.notify(conn, &report).await {
        warn!("hid notify failed: {:?}", err);
    }
}

async fn advertise<'values, 'server, C: Controller>(
    name: &'values str,
    peripheral: &mut Peripheral<'values, C, DefaultPacketPool>,
    server: &'server Server<'values>,
) -> Result<GattConnection<'values, 'server, DefaultPacketPool>, BleHostError<C::Error>> {
    let mut advertiser_data = [0u8; 31];
    let len = AdStructure::encode_slice(
        &[
            AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED),
            AdStructure::IncompleteServiceUuids16(&[service::HUMAN_INTERFACE_DEVICE.to_le_bytes()]),
            AdStructure::CompleteLocalName(name.as_bytes()),
        ],
        &mut advertiser_data,
    )?;

    let advertiser = peripheral
        .advertise(
            &Default::default(),
            Advertisement::ConnectableScannableUndirected {
                adv_data: &advertiser_data[..len],
                scan_data: &[],
            },
        )
        .await?;
    info!("ble advertising");
    Ok(advertiser.accept().await?.with_attribute_server(server)?)
}

fn apply_modifier_event(hid: &mut HidKeyboardState, event: KeyEvent) -> Option<u8> {
    let bit = match event.key {
        Key::Special(SpecialKey::Shift) => MOD_LSHIFT,
        Key::Special(SpecialKey::Ctrl) => MOD_LCTRL,
        Key::Special(SpecialKey::Alt) => MOD_LALT,
        Key::Special(SpecialKey::Opt) => MOD_LMETA,
        _ => return None,
    };

    if event.pressed {
        hid.modifiers |= bit;
    } else {
        hid.modifiers &= !bit;
    }
    Some(hid.modifiers)
}

fn keyboard_report(modifiers: u8, usage: u8) -> [u8; 8] {
    [modifiers, 0, usage, 0, 0, 0, 0, 0]
}

fn encode_key(key: Key) -> Option<(u8, u8)> {
    match key {
        Key::Char(ch) => encode_ascii(ch),
        Key::Special(SpecialKey::Enter) => Some((0x28, 0)),
        Key::Special(SpecialKey::Esc) => Some((0x29, 0)),
        Key::Special(SpecialKey::Backspace) => Some((0x2A, 0)),
        Key::Special(SpecialKey::Tab) => Some((0x2B, 0)),
        Key::Special(SpecialKey::Right) => Some((0x4F, 0)),
        Key::Special(SpecialKey::Left) => Some((0x50, 0)),
        Key::Special(SpecialKey::Down) => Some((0x51, 0)),
        Key::Special(SpecialKey::Up) => Some((0x52, 0)),
        Key::Special(SpecialKey::Fn)
        | Key::Special(SpecialKey::Shift)
        | Key::Special(SpecialKey::Ctrl)
        | Key::Special(SpecialKey::Alt)
        | Key::Special(SpecialKey::Opt) => None,
    }
}

fn encode_ascii(ch: char) -> Option<(u8, u8)> {
    match ch {
        'a'..='z' => Some((0x04 + (ch as u8 - b'a'), 0)),
        'A'..='Z' => Some((0x04 + (ch as u8 - b'A'), 0)),
        '1'..='9' => Some((0x1E + (ch as u8 - b'1'), 0)),
        '0' => Some((0x27, 0)),
        '!' => Some((0x1E, 0)),
        '@' => Some((0x1F, 0)),
        '#' => Some((0x20, 0)),
        '$' => Some((0x21, 0)),
        '%' => Some((0x22, 0)),
        '^' => Some((0x23, 0)),
        '&' => Some((0x24, 0)),
        '*' => Some((0x25, 0)),
        '(' => Some((0x26, 0)),
        ')' => Some((0x27, 0)),
        ' ' => Some((0x2C, 0)),
        '-' | '_' => Some((0x2D, 0)),
        '=' | '+' => Some((0x2E, 0)),
        '[' | '{' => Some((0x2F, 0)),
        ']' | '}' => Some((0x30, 0)),
        '\\' | '|' => Some((0x31, 0)),
        ';' | ':' => Some((0x33, 0)),
        '\'' | '"' => Some((0x34, 0)),
        '`' | '~' => Some((0x35, 0)),
        ',' | '<' => Some((0x36, 0)),
        '.' | '>' => Some((0x37, 0)),
        '/' | '?' => Some((0x38, 0)),
        _ => None,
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
    Text::new("BLE Keyboard", Point::new(16, 28), title_style).draw(display)?;
    Ok(())
}

fn draw_dynamic_ui<D>(display: &mut D, ui: UiState) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let pixels = unsafe { &mut *core::ptr::addr_of_mut!(DYNAMIC_FB) };
    let mut canvas = FrameBuffer::new(pixels, DYNAMIC_FB_W, DYNAMIC_FB_H);
    let body_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(20, 56, 31));
    let dim_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(16, 28, 20));
    let accent = if ui.connected {
        Rgb565::new(8, 60, 18)
    } else {
        Rgb565::new(31, 42, 8)
    };

    let _ = canvas.clear(PANEL_BG);

    let mut line = String::<48>::new();
    let _ = write!(line, "State {}", ui.status);
    let _ = Text::new(&line, Point::new(0, 10), body_style).draw(&mut canvas);

    line.clear();
    let _ = write!(
        line,
        "Link  {}",
        if ui.connected { "connected" } else { "waiting" }
    );
    let _ = Text::new(&line, Point::new(0, 24), body_style).draw(&mut canvas);

    line.clear();
    let _ = write!(line, "Mods 0x{:02X}", ui.modifiers);
    let _ = Text::new(&line, Point::new(0, 38), dim_style).draw(&mut canvas);

    line.clear();
    let _ = write!(line, "Last {}", format_key_label(ui.last_key));
    let _ = Text::new(&line, Point::new(0, 52), body_style).draw(&mut canvas);

    line.clear();
    let _ = write!(line, "Host pair/connect then type");
    let _ = Text::new(&line, Point::new(0, 66), dim_style).draw(&mut canvas);

    Rectangle::new(Point::new(146, 4), Size::new(52, 18))
        .into_styled(
            PrimitiveStyleBuilder::new()
                .stroke_color(accent)
                .stroke_width(2)
                .fill_color(PANEL_BG)
                .build(),
        )
        .draw(&mut canvas)
        .ok();

    line.clear();
    let _ = write!(line, "{}", if ui.connected { "LIVE" } else { "ADV" });
    let _ = Text::new(&line, Point::new(160, 16), body_style).draw(&mut canvas);

    display.fill_contiguous(&DYNAMIC_RECT, canvas.pixels.iter().copied())
}

fn format_key_label(key: Option<Key>) -> String<24> {
    let mut out = String::<24>::new();
    match key {
        Some(Key::Char(ch)) => {
            let _ = write!(out, "{}", ch);
        }
        Some(Key::Special(special)) => {
            let label = match special {
                SpecialKey::Fn => "Fn",
                SpecialKey::Shift => "Shift",
                SpecialKey::Ctrl => "Ctrl",
                SpecialKey::Alt => "Alt",
                SpecialKey::Opt => "Opt",
                SpecialKey::Tab => "Tab",
                SpecialKey::Enter => "Enter",
                SpecialKey::Backspace => "Backspace",
                SpecialKey::Esc => "Esc",
                SpecialKey::Up => "Up",
                SpecialKey::Down => "Down",
                SpecialKey::Left => "Left",
                SpecialKey::Right => "Right",
            };
            let _ = write!(out, "{}", label);
        }
        None => {
            let _ = write!(out, "-");
        }
    }
    out
}
