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
    battery::{battery_level_percent_from_mv, battery_voltage_mv_from_adc_mv},
    ble::bond_store::{BondFlash, clear_bond, load_bond, load_record, save_bond, store_record},
    board::{Board, BoardI2c},
    buddy::character::{
        CharacterPack, CharacterTransfer, DEFAULT_CHARACTER_NAME, DEVICE_NAME_MAX,
        FinalizeInstallError, XFER_NAME_MAX, XFER_PATH_MAX, append_transfer_chunk, begin_transfer,
        ensure_default_character, finalize_transfer, load_character_pack, open_transfer_file,
    },
    display::build_cardputer_display,
    init_logging,
    keyboard::{Key, SpecialKey, Tca8418Keyboard},
    sdcard::{new_sdcard, new_volume_manager, prepare_sdcard},
};
use embassy_embedded_hal::adapter::BlockingAsync;
use embassy_executor::Spawner;
use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_time::{Duration, Instant, Timer};
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_6X10, ascii::FONT_10X20},
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{Circle, PrimitiveStyle, PrimitiveStyleBuilder, Rectangle},
    text::Text,
};
use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};
use esp_backtrace as _;
use esp_hal::{
    analog::adc::{Adc, AdcCalCurve, AdcConfig, Attenuation},
    efuse::Efuse,
};
use esp_radio::ble::controller::BleConnector;
use esp_storage::FlashStorage;
use heapless::{String, Vec};
use log::{info, warn};
use rand_chacha::ChaCha8Rng;
use rand_core::SeedableRng;
use sequential_storage::cache::NoCache;
use serde::{Deserialize, Serialize};
use serde_json_core::{de::from_slice, ser::to_slice as json_to_slice};
use trouble_host::prelude::*;

esp_bootloader_esp_idf::esp_app_desc!();

const CONNECTIONS_MAX: usize = 1;
const L2CAP_CHANNELS_MAX: usize = 4;
const BLE_VALUE_MAX: usize = 180;
const BOND_BUFFER_BYTES: usize = 128;
const BOND_FLASH_KEY: u8 = 1;
const OWNER_FLASH_KEY: u8 = 2;
const NAME_FLASH_KEY: u8 = 3;
const STATS_FLASH_KEY: u8 = 4;
const CHAR_FLASH_KEY: u8 = 5;
const RX_LINE_MAX: usize = 2048;
const ENTRY_MAX: usize = 6;
const ENTRY_TEXT_MAX: usize = 768;
const MSG_MAX: usize = 192;
const TOOL_MAX: usize = 20;
const PROMPT_ID_MAX: usize = 40;
const PROMPT_HINT_MAX: usize = 96;
const OWNER_MAX: usize = 24;
const TX_JSON_MAX: usize = 512;
const TURN_ROLE_MAX: usize = 12;
const TURN_TEXT_MAX: usize = 256;
const TOKENS_PER_LEVEL: u32 = 50_000;

const PANEL_BG: Rgb565 = Rgb565::new(0, 3, 2);
const DYNAMIC_RECT: Rectangle = Rectangle::new(Point::new(12, 12), Size::new(216, 111));
const DYNAMIC_FB_W: usize = 216;
const DYNAMIC_FB_H: usize = 111;
static mut DYNAMIC_FB: [Rgb565; DYNAMIC_FB_W * DYNAMIC_FB_H] =
    [PANEL_BG; DYNAMIC_FB_W * DYNAMIC_FB_H];

#[gatt_service(uuid = "6e400001-b5a3-f393-e0a9-e50e24dcca9e")]
struct NusService {
    #[characteristic(
        uuid = "6e400002-b5a3-f393-e0a9-e50e24dcca9e",
        write,
        write_without_response,
        value = GattBytes::<BLE_VALUE_MAX>::new(),
        permissions(write = encrypted)
    )]
    rx: GattBytes<BLE_VALUE_MAX>,
    #[characteristic(
        uuid = "6e400003-b5a3-f393-e0a9-e50e24dcca9e",
        notify,
        value = GattBytes::<BLE_VALUE_MAX>::new(),
        permissions(cccd = encrypted)
    )]
    tx: GattBytes<BLE_VALUE_MAX>,
}

#[gatt_server(mutex_type = CriticalSectionRawMutex)]
struct Server {
    nus: NusService,
}

#[derive(Clone, Serialize, Deserialize)]
enum StoredTextRecord<const N: usize> {
    Empty,
    Text(HString<N>),
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct PersistedStats {
    approvals: u16,
    denials: u16,
    velocity: [u16; 8],
    vel_idx: u8,
    vel_count: u8,
    level: u8,
    tokens: u32,
    nap_seconds: u32,
}

type HString<const N: usize> = String<N>;
type HVec<T, const N: usize> = Vec<T, N>;

#[derive(Clone)]
struct GattBytes<const N: usize> {
    len: usize,
    data: [u8; N],
}

impl<const N: usize> GattBytes<N> {
    const fn new() -> Self {
        Self {
            len: 0,
            data: [0; N],
        }
    }

    fn from_slice(data: &[u8]) -> Result<Self, trouble_host::types::gatt_traits::FromGattError> {
        if data.len() > N {
            return Err(trouble_host::types::gatt_traits::FromGattError::InvalidLength);
        }
        let mut out = Self::new();
        out.data[..data.len()].copy_from_slice(data);
        out.len = data.len();
        Ok(out)
    }
}

impl<const N: usize> Default for GattBytes<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> trouble_host::types::gatt_traits::AsGatt for GattBytes<N> {
    const MIN_SIZE: usize = 0;
    const MAX_SIZE: usize = N;

    fn as_gatt(&self) -> &[u8] {
        &self.data[..self.len]
    }
}

impl<const N: usize> trouble_host::types::gatt_traits::FromGatt for GattBytes<N> {
    fn from_gatt(data: &[u8]) -> Result<Self, trouble_host::types::gatt_traits::FromGattError> {
        Self::from_slice(data)
    }
}

#[derive(Clone, Deserialize)]
struct PromptWire {
    #[serde(default)]
    id: HString<PROMPT_ID_MAX>,
    #[serde(default)]
    tool: HString<TOOL_MAX>,
    #[serde(default)]
    hint: HString<PROMPT_HINT_MAX>,
}

#[derive(Clone, Deserialize)]
struct IncomingLine {
    total: Option<u32>,
    running: Option<u8>,
    waiting: Option<u8>,
    completed: Option<bool>,
    tokens: Option<u32>,
    tokens_today: Option<u32>,
    #[serde(default)]
    msg: Option<HString<MSG_MAX>>,
    #[serde(default)]
    entries: Option<HVec<HString<ENTRY_TEXT_MAX>, ENTRY_MAX>>,
    #[serde(default)]
    prompt: Option<PromptWire>,
    #[serde(default)]
    evt: Option<HString<8>>,
    #[serde(default)]
    role: Option<HString<TURN_ROLE_MAX>>,
    #[serde(default)]
    content: Option<HVec<TurnContentWire, 8>>,
    #[serde(default)]
    cmd: Option<HString<16>>,
    #[serde(default)]
    name: Option<HString<OWNER_MAX>>,
    #[serde(default)]
    path: Option<HString<XFER_PATH_MAX>>,
    size: Option<u32>,
    #[serde(default)]
    d: Option<HString<RX_LINE_MAX>>,
    #[serde(default)]
    time: Option<[i64; 2]>,
}

#[derive(Deserialize)]
struct IncomingLineLite {
    total: Option<u32>,
    running: Option<u8>,
    waiting: Option<u8>,
    completed: Option<bool>,
    tokens: Option<u32>,
    tokens_today: Option<u32>,
    #[serde(default)]
    msg: Option<HString<512>>,
}

#[derive(Deserialize)]
struct IncomingEntriesProbe {
    #[serde(default)]
    entries: Option<HVec<HString<RX_LINE_MAX>, 16>>,
}

#[derive(Clone, Default, Deserialize)]
struct TurnContentWire {
    #[serde(default, rename = "type")]
    kind: HString<16>,
    #[serde(default)]
    text: HString<TURN_TEXT_MAX>,
    #[serde(default)]
    name: HString<TURN_TEXT_MAX>,
}

#[derive(Clone, Default)]
struct PromptState {
    id: HString<PROMPT_ID_MAX>,
    tool: HString<TOOL_MAX>,
    hint: HString<PROMPT_HINT_MAX>,
}

#[derive(Clone, Default)]
struct BuddyState {
    total: u8,
    running: u8,
    waiting: u8,
    completed: bool,
    tokens: u32,
    tokens_today: u32,
    msg: HString<MSG_MAX>,
    entries: HVec<HString<ENTRY_TEXT_MAX>, ENTRY_MAX>,
    prompt: Option<PromptState>,
    owner: HString<OWNER_MAX>,
    pet_name: HString<DEVICE_NAME_MAX>,
    line_gen: u16,
    last_update: Option<Instant>,
    synced_epoch_local: Option<i64>,
    synced_at: Option<Instant>,
    stats: PersistedStats,
    last_prompt_started: Option<Instant>,
    last_prompt_id: HString<PROMPT_ID_MAX>,
    last_turn_role: HString<TURN_ROLE_MAX>,
    last_turn_summary: HString<TURN_TEXT_MAX>,
    reaction_until: Option<Instant>,
    reaction_mood: Option<CharacterMood>,
}

impl BuddyState {
    fn apply(&mut self, incoming: IncomingLine) {
        if let Some(total) = incoming.total {
            self.total = total.min(u32::from(u8::MAX)) as u8;
        }
        if let Some(running) = incoming.running {
            self.running = running;
        }
        if let Some(waiting) = incoming.waiting {
            self.waiting = waiting;
        }
        if let Some(completed) = incoming.completed {
            self.completed = completed;
        }
        if let Some(tokens) = incoming.tokens {
            self.apply_bridge_tokens(tokens);
            self.tokens = tokens;
        }
        if let Some(tokens_today) = incoming.tokens_today {
            self.tokens_today = tokens_today;
        }
        if let Some(msg) = incoming.msg {
            self.msg = msg;
        }
        if let Some(entries) = incoming.entries {
            if self.entries != entries {
                self.line_gen = self.line_gen.wrapping_add(1);
            }
            self.entries = entries;
        }
        if let Some(owner) = incoming.name {
            self.owner = owner;
        }
        if incoming.evt.as_deref() == Some("turn") {
            if let Some(role) = incoming.role {
                self.last_turn_role = role;
            }
            self.last_turn_summary.clear();
            let mut wrote = false;
            if let Some(content) = incoming.content {
                for item in content {
                    if item.kind.as_str() == "text" && !item.text.is_empty() {
                        let _ = self.last_turn_summary.push_str(item.text.as_str());
                        wrote = true;
                        break;
                    }
                    if !item.name.is_empty() {
                        let _ = write!(
                            self.last_turn_summary,
                            "{} {}",
                            item.kind.as_str(),
                            item.name.as_str()
                        );
                        wrote = true;
                        break;
                    }
                }
            }
            if !wrote {
                let _ = write!(
                    self.last_turn_summary,
                    "turn {}",
                    self.last_turn_role.as_str()
                );
            }
        }
        let next_prompt = incoming.prompt.map(|prompt| PromptState {
            id: prompt.id,
            tool: prompt.tool,
            hint: prompt.hint,
        });
        let next_prompt_id = next_prompt.as_ref().map(|p| p.id.as_str()).unwrap_or("");
        if next_prompt_id != self.last_prompt_id.as_str() {
            self.last_prompt_started = if next_prompt.is_some() {
                Some(Instant::now())
            } else {
                None
            };
            self.last_prompt_id.clear();
            let _ = self.last_prompt_id.push_str(next_prompt_id);
        }
        self.prompt = next_prompt;
        if let Some(time) = incoming.time {
            self.synced_epoch_local = Some(time[0].saturating_add(time[1]));
            self.synced_at = Some(Instant::now());
        }
        self.last_update = Some(Instant::now());
    }

    fn apply_bridge_tokens(&mut self, bridge_total: u32) {
        if self.tokens == 0 {
            self.stats.tokens = bridge_total;
            self.stats.level = (self.stats.tokens / TOKENS_PER_LEVEL) as u8;
            return;
        }
        if bridge_total < self.tokens {
            return;
        }
        let delta = bridge_total.saturating_sub(self.tokens);
        self.stats.tokens = self.stats.tokens.saturating_add(delta);
        self.stats.level = (self.stats.tokens / TOKENS_PER_LEVEL) as u8;
    }

    fn record_approval(&mut self) {
        self.stats.approvals = self.stats.approvals.saturating_add(1);
        self.reaction_mood = Some(CharacterMood::Heart);
        self.reaction_until = Some(Instant::now() + Duration::from_secs(2));
        if let Some(started) = self.last_prompt_started {
            let secs = Instant::now()
                .saturating_duration_since(started)
                .as_secs()
                .min(u64::from(u16::MAX)) as u16;
            let idx = self.stats.vel_idx as usize;
            self.stats.velocity[idx] = secs;
            self.stats.vel_idx = ((idx + 1) % self.stats.velocity.len()) as u8;
            self.stats.vel_count = self
                .stats
                .vel_count
                .saturating_add(1)
                .min(self.stats.velocity.len() as u8);
        }
    }

    fn record_denial(&mut self) {
        self.stats.denials = self.stats.denials.saturating_add(1);
        self.reaction_mood = Some(CharacterMood::Dizzy);
        self.reaction_until = Some(Instant::now() + Duration::from_secs(2));
    }

    fn median_velocity(&self) -> u16 {
        let n = self.stats.vel_count as usize;
        if n == 0 {
            return 0;
        }
        let mut tmp = self.stats.velocity;
        let slice = &mut tmp[..n];
        slice.sort_unstable();
        slice[n / 2]
    }

    fn prompt_wait_seconds(&self) -> u32 {
        self.last_prompt_started
            .map(|t| Instant::now().saturating_duration_since(t).as_secs() as u32)
            .unwrap_or(0)
    }

    fn connected(&self) -> bool {
        self.last_update
            .map(|seen| Instant::now().saturating_duration_since(seen) <= Duration::from_secs(30))
            .unwrap_or(false)
    }

    fn local_clock_hm(&self) -> Option<(u8, u8)> {
        let base = self.synced_epoch_local?;
        let synced_at = self.synced_at?;
        let now = base
            + Instant::now()
                .saturating_duration_since(synced_at)
                .as_secs() as i64;
        let sec_of_day = now.rem_euclid(86_400);
        Some(((sec_of_day / 3600) as u8, ((sec_of_day % 3600) / 60) as u8))
    }
}

#[derive(Clone, Copy)]
struct BatteryReading {
    battery_mv: u16,
    percent: u8,
    usb: bool,
    current_ma: i16,
}

impl Default for BatteryReading {
    fn default() -> Self {
        Self {
            battery_mv: 0,
            percent: 0,
            usb: false,
            current_ma: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum UiPage {
    #[default]
    Summary,
    Transcript,
    Claude,
    Device,
    Bluetooth,
}

#[derive(Clone, Default)]
struct UiState {
    passkey: Option<HString<6>>,
    paired: bool,
    connected: bool,
    response_sent: bool,
    entry_scroll: usize,
    page: UiPage,
    last_anim_redraw: Option<Instant>,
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
            if x < self.width && y < self.height {
                self.pixels[y * self.width + x] = color;
            }
        }
        Ok(())
    }

    fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
        self.pixels.fill(color);
        Ok(())
    }
}

#[derive(Serialize)]
struct Ack<'a> {
    ack: &'a str,
    ok: bool,
    n: u32,
}

#[derive(Serialize)]
struct PermissionCmd<'a> {
    cmd: &'a str,
    id: &'a str,
    decision: &'a str,
}

#[derive(Serialize)]
struct StatusBat {
    pct: u8,
    #[serde(rename = "mV")]
    mv: u16,
    #[serde(rename = "mA", skip_serializing_if = "Option::is_none")]
    ma: Option<i16>,
    usb: bool,
}

#[derive(Serialize)]
struct StatusSys {
    up: u32,
    heap: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    fs_free: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fs_total: Option<u32>,
}

#[derive(Serialize)]
struct StatusStats {
    appr: u16,
    deny: u16,
    vel: u16,
    nap: u32,
    lvl: u8,
}

#[derive(Serialize)]
struct StatusData<'a> {
    name: &'a str,
    owner: &'a str,
    sec: bool,
    bat: StatusBat,
    sys: StatusSys,
    stats: StatusStats,
}

#[derive(Serialize)]
struct StatusAck<'a> {
    ack: &'a str,
    ok: bool,
    data: StatusData<'a>,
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
        adc1,
        battery_adc,
        sd,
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
        .expect("failed to init display");
    let mut keyboard = Tca8418Keyboard::new_and_init(i2c).expect("failed to init keyboard");
    draw_static_ui(&mut display).expect("failed to draw static UI");

    let cardputer_rs::board::SdParts {
        spi: sd_spi,
        cs: sd_cs,
    } = sd;
    let sdcard = new_sdcard(sd_spi, sd_cs);
    prepare_sdcard(&sdcard).expect("failed to initialize SD card");
    let volume_mgr = new_volume_manager(sdcard);
    let _ = ensure_default_character(&volume_mgr);

    let mut adc_config = AdcConfig::new();
    let mut battery_pin =
        adc_config.enable_pin_with_cal::<_, AdcCalCurve<_>>(battery_adc, Attenuation::_11dB);
    let mut adc1 = Adc::new(adc1, adc_config);
    let adc_mv = adc1.read_blocking(&mut battery_pin);
    let battery_mv = battery_voltage_mv_from_adc_mv(adc_mv);
    let battery = BatteryReading {
        battery_mv,
        percent: battery_level_percent_from_mv(battery_mv),
        usb: false,
        current_ma: 0,
    };

    let connector =
        BleConnector::new(bt, Default::default()).expect("failed to init BLE connector");
    let controller: ExternalController<_, 20> = ExternalController::new(connector);
    let mut seed = [0u8; 32];
    let entropy = esp_hal::rng::Rng::new();
    for chunk in seed.chunks_exact_mut(4) {
        chunk.copy_from_slice(&entropy.random().to_le_bytes());
    }
    let mut rng = ChaCha8Rng::from_seed(seed);

    let mut resources: HostResources<_, DefaultPacketPool, CONNECTIONS_MAX, L2CAP_CHANNELS_MAX> =
        HostResources::new();
    let mac = Efuse::mac_address();
    let mut device_name = HString::<DEVICE_NAME_MAX>::new();
    let _ = write!(device_name, "Claude-{:02X}{:02X}", mac[4], mac[5]);
    let address = Address::random([0xFF, 0x8F, 0x08, 0x05, 0xE4, 0xFF]);
    let stack = trouble_host::new(controller, &mut resources)
        .set_random_address(address)
        .set_random_generator_seed(&mut rng)
        .set_io_capabilities(IoCapabilities::DisplayOnly)
        .build();

    let flash_storage = FlashStorage::new(flash);
    let erase_size = <FlashStorage as NorFlash>::ERASE_SIZE as u32;
    let capacity = flash_storage.capacity() as u32;
    let storage_range = (capacity - erase_size * 2)..capacity;
    let mut flash = BlockingAsync::new(flash_storage);
    let mut bond_cache = NoCache::new();
    let mut bond_buffer = [0u8; BOND_BUFFER_BYTES];
    let stored_bond = load_bond(
        &mut flash,
        storage_range.clone(),
        &mut bond_cache,
        &mut bond_buffer,
        BOND_FLASH_KEY,
    )
    .await;
    if let Some(bond) = stored_bond.as_ref() {
        info!("restoring stored bond");
        stack
            .add_bond_information(bond.clone())
            .expect("failed to restore bond");
    }
    let stored_owner = load_record::<StoredTextRecord<OWNER_MAX>>(
        &mut flash,
        storage_range.clone(),
        &mut bond_cache,
        &mut bond_buffer,
        OWNER_FLASH_KEY,
    )
    .await;
    let stored_name = load_record::<StoredTextRecord<DEVICE_NAME_MAX>>(
        &mut flash,
        storage_range.clone(),
        &mut bond_cache,
        &mut bond_buffer,
        NAME_FLASH_KEY,
    )
    .await;
    let stored_stats = load_record::<PersistedStats>(
        &mut flash,
        storage_range.clone(),
        &mut bond_cache,
        &mut bond_buffer,
        STATS_FLASH_KEY,
    )
    .await
    .unwrap_or_default();
    let stored_character = load_record::<StoredTextRecord<XFER_NAME_MAX>>(
        &mut flash,
        storage_range.clone(),
        &mut bond_cache,
        &mut bond_buffer,
        CHAR_FLASH_KEY,
    )
    .await;

    let runner = stack.runner();
    let mut peripheral = stack.peripheral();
    let server = Server::new_with_config(GapConfig::Peripheral(PeripheralConfig {
        name: device_name.as_str(),
        appearance: &appearance::human_interface_device::GENERIC_HUMAN_INTERFACE_DEVICE,
    }))
    .expect("failed to build NUS server");

    info!("claude buddy demo ready as {}", device_name);

    select(
        ble_runner_task(runner),
        app_loop(
            &mut display,
            &mut keyboard,
            &mut peripheral,
            &server,
            &mut flash,
            storage_range,
            stored_bond,
            &device_name,
            battery,
            &volume_mgr,
            stored_owner,
            stored_name,
            stored_character,
            stored_stats,
        ),
    )
    .await;

    unreachable!();
}

async fn ble_runner_task<C: Controller, P: PacketPool>(mut runner: Runner<'_, C, P>) -> ! {
    loop {
        runner.run().await.expect("BLE runner failed");
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "bring-up loop keeps device state explicit"
)]
async fn app_loop<'a, D, C>(
    display: &mut D,
    keyboard: &mut Tca8418Keyboard<BoardI2c>,
    peripheral: &mut Peripheral<'a, C, DefaultPacketPool>,
    server: &Server<'a>,
    flash: &mut BondFlash,
    storage_range: Range<u32>,
    mut stored_bond: Option<BondInformation>,
    device_name: &'a HString<DEVICE_NAME_MAX>,
    battery: BatteryReading,
    volume_mgr: &'a cardputer_rs::sdcard::SdVolumeManager<'a>,
    stored_owner: Option<StoredTextRecord<OWNER_MAX>>,
    stored_name: Option<StoredTextRecord<DEVICE_NAME_MAX>>,
    stored_character: Option<StoredTextRecord<XFER_NAME_MAX>>,
    stored_stats: PersistedStats,
) -> !
where
    D: DrawTarget<Color = Rgb565>,
    C: Controller,
{
    let mut state = BuddyState::default();
    let mut ui = UiState::default();
    let mut active_name = device_name.clone();
    let mut character = CharacterPack::default();
    let mut transfer = CharacterTransfer::default();
    let mut cache = NoCache::new();
    let mut bond_buffer = [0u8; BOND_BUFFER_BYTES];
    if let Some(StoredTextRecord::Text(owner)) = stored_owner {
        state.owner = owner;
    }
    if let Some(StoredTextRecord::Text(name)) = stored_name {
        active_name = name.clone();
        state.pet_name = name;
    } else {
        state.pet_name = active_name.clone();
    }
    if let Some(StoredTextRecord::Text(folder)) = stored_character {
        if let Some(installed) = load_character_pack(volume_mgr, folder.as_str()) {
            character = installed;
        }
    }
    if character.display_name.is_empty() {
        if let Some(default_pack) = load_character_pack(volume_mgr, DEFAULT_CHARACTER_NAME) {
            character = default_pack.clone();
            if active_name.as_str() == device_name.as_str() {
                active_name = default_pack.display_name.clone();
                state.pet_name = active_name.clone();
            }
        }
    }
    if !active_name.is_empty() {
        character.display_name = active_name.clone();
    } else if !character.display_name.is_empty() {
        active_name = character.display_name.clone();
        state.pet_name = active_name.clone();
    }
    state.stats = stored_stats;
    let _ = draw_dynamic_ui(
        display,
        &state,
        &transfer,
        &character,
        ui.clone(),
        battery,
        active_name.as_str(),
    );

    loop {
        match advertise(device_name.as_str(), peripheral, server).await {
            Ok(conn) => {
                info!("buddy connected");
                conn.raw()
                    .set_bondable(true)
                    .expect("failed to set bondable");
                let _ = conn.raw().request_security();
                ui.connected = true;
                ui.paired = false;
                ui.passkey = None;
                ui.response_sent = false;
                let _ = draw_dynamic_ui(
                    display,
                    &state,
                    &transfer,
                    &character,
                    ui.clone(),
                    battery,
                    active_name.as_str(),
                );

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
                    &mut active_name,
                    volume_mgr,
                    &mut transfer,
                    &mut character,
                    &mut state,
                    &mut ui,
                    battery,
                )
                .await;

                ui.connected = false;
                ui.paired = false;
                ui.passkey = None;
                let _ = draw_dynamic_ui(
                    display,
                    &state,
                    &transfer,
                    &character,
                    ui.clone(),
                    battery,
                    active_name.as_str(),
                );
                Timer::after(Duration::from_millis(350)).await;
            }
            Err(err) => {
                warn!("advertise failed: {:?}", err);
                Timer::after(Duration::from_secs(1)).await;
            }
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "connection task carries explicit session state"
)]
async fn connection_loop<'a, D, P>(
    display: &mut D,
    keyboard: &mut Tca8418Keyboard<BoardI2c>,
    server: &Server<'_>,
    conn: &GattConnection<'_, '_, P>,
    flash: &mut BondFlash,
    storage_range: Range<u32>,
    cache: &mut NoCache,
    bond_buffer: &mut [u8],
    stored_bond: &mut Option<BondInformation>,
    active_name: &mut HString<DEVICE_NAME_MAX>,
    volume_mgr: &'a cardputer_rs::sdcard::SdVolumeManager<'a>,
    transfer: &mut CharacterTransfer,
    character: &mut CharacterPack,
    state: &mut BuddyState,
    ui: &mut UiState,
    battery: BatteryReading,
) where
    D: DrawTarget<Color = Rgb565>,
    P: PacketPool,
{
    let mut rx_line = HVec::<u8, RX_LINE_MAX>::new();
    let mut tx_buf = [0u8; TX_JSON_MAX];

    loop {
        match select(conn.next(), Timer::after(Duration::from_millis(20))).await {
            Either::First(event) => match event {
                GattConnectionEvent::Disconnected { reason } => {
                    info!("buddy disconnected: {:?}", reason);
                    break;
                }
                GattConnectionEvent::PassKeyDisplay(key) => {
                    info!("display passkey {}", key);
                    let mut passkey = HString::<6>::new();
                    let _ = write!(passkey, "{}", key);
                    ui.passkey = Some(passkey);
                    let _ = draw_dynamic_ui(
                        display,
                        state,
                        transfer,
                        character,
                        ui.clone(),
                        battery,
                        active_name.as_str(),
                    );
                }
                GattConnectionEvent::PairingComplete {
                    security_level,
                    bond,
                } => {
                    info!("pairing complete: {:?}", security_level);
                    ui.paired = true;
                    ui.passkey = None;
                    if let Some(bond) = bond {
                        if let Err(err) = save_bond(
                            flash,
                            storage_range.clone(),
                            cache,
                            bond_buffer,
                            BOND_FLASH_KEY,
                            &bond,
                        )
                        .await
                        {
                            warn!("failed to store bond: {:?}", err);
                        } else {
                            *stored_bond = Some(bond);
                        }
                    }
                    let _ = draw_dynamic_ui(
                        display,
                        state,
                        transfer,
                        character,
                        ui.clone(),
                        battery,
                        active_name.as_str(),
                    );
                }
                GattConnectionEvent::PairingFailed(err) => {
                    warn!("pairing failed: {:?}", err);
                    ui.paired = false;
                    ui.passkey = None;
                    let _ = draw_dynamic_ui(
                        display,
                        state,
                        transfer,
                        character,
                        ui.clone(),
                        battery,
                        active_name.as_str(),
                    );
                }
                GattConnectionEvent::Gatt { event } => {
                    match &event {
                        GattEvent::Write(write) if write.handle() == server.nus.rx.handle => {
                            push_and_process_bytes(
                                write.data(),
                                &mut rx_line,
                                conn,
                                server,
                                state,
                                ui,
                                flash,
                                storage_range.clone(),
                                cache,
                                bond_buffer,
                                stored_bond,
                                active_name,
                                volume_mgr,
                                transfer,
                                character,
                                battery,
                                display,
                                &mut tx_buf,
                            )
                            .await;
                        }
                        GattEvent::NotAllowed(na) => {
                            warn!("gatt not allowed handle={}", na.handle());
                        }
                        _ => {}
                    }

                    match event.accept() {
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
                        Err(_) => break,
                    };

                    if !event.pressed {
                        continue;
                    }

                    if let Some(prompt) = &state.prompt {
                        match event.key {
                            Key::Special(SpecialKey::Enter) => {
                                let cmd = PermissionCmd {
                                    cmd: "permission",
                                    id: prompt.id.as_str(),
                                    decision: "once",
                                };
                                if send_json(conn, server, &cmd, &mut tx_buf).await.is_ok() {
                                    state.record_approval();
                                    if let Err(err) = store_record(
                                        flash,
                                        storage_range.clone(),
                                        cache,
                                        bond_buffer,
                                        STATS_FLASH_KEY,
                                        &state.stats,
                                    )
                                    .await
                                    {
                                        warn!("failed to store stats: {:?}", err);
                                    }
                                    ui.response_sent = true;
                                    dirty = true;
                                }
                            }
                            Key::Special(SpecialKey::Backspace) => {
                                let cmd = PermissionCmd {
                                    cmd: "permission",
                                    id: prompt.id.as_str(),
                                    decision: "deny",
                                };
                                if send_json(conn, server, &cmd, &mut tx_buf).await.is_ok() {
                                    state.record_denial();
                                    if let Err(err) = store_record(
                                        flash,
                                        storage_range.clone(),
                                        cache,
                                        bond_buffer,
                                        STATS_FLASH_KEY,
                                        &state.stats,
                                    )
                                    .await
                                    {
                                        warn!("failed to store stats: {:?}", err);
                                    }
                                    ui.response_sent = true;
                                    dirty = true;
                                }
                            }
                            _ => {}
                        }
                    } else {
                        match event.key {
                            Key::Special(SpecialKey::Left) => {
                                ui.page = match ui.page {
                                    UiPage::Summary => UiPage::Bluetooth,
                                    UiPage::Transcript => UiPage::Summary,
                                    UiPage::Claude => UiPage::Transcript,
                                    UiPage::Device => UiPage::Claude,
                                    UiPage::Bluetooth => UiPage::Device,
                                };
                                dirty = true;
                            }
                            Key::Special(SpecialKey::Right) | Key::Special(SpecialKey::Tab) => {
                                ui.page = match ui.page {
                                    UiPage::Summary => UiPage::Transcript,
                                    UiPage::Transcript => UiPage::Claude,
                                    UiPage::Claude => UiPage::Device,
                                    UiPage::Device => UiPage::Bluetooth,
                                    UiPage::Bluetooth => UiPage::Summary,
                                };
                                dirty = true;
                            }
                            Key::Special(SpecialKey::Up) => {
                                if ui.entry_scroll > 0 {
                                    ui.entry_scroll -= 1;
                                    dirty = true;
                                }
                            }
                            Key::Special(SpecialKey::Down) => {
                                let max_scroll = state.entries.len().saturating_sub(4);
                                if ui.entry_scroll < max_scroll {
                                    ui.entry_scroll += 1;
                                    dirty = true;
                                }
                            }
                            _ => {}
                        }
                    }
                }

                if dirty {
                    ui.last_anim_redraw = Some(Instant::now());
                    let _ = draw_dynamic_ui(
                        display,
                        state,
                        transfer,
                        character,
                        ui.clone(),
                        battery,
                        active_name.as_str(),
                    );
                } else if ui
                    .last_anim_redraw
                    .map(|at| {
                        Instant::now().saturating_duration_since(at) >= Duration::from_millis(250)
                    })
                    .unwrap_or(true)
                {
                    ui.last_anim_redraw = Some(Instant::now());
                    let _ = draw_dynamic_ui(
                        display,
                        state,
                        transfer,
                        character,
                        ui.clone(),
                        battery,
                        active_name.as_str(),
                    );
                }
            }
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "line processing updates protocol, BLE, and UI state together"
)]
async fn push_and_process_bytes<'a, D, P>(
    bytes: &[u8],
    rx_line: &mut HVec<u8, RX_LINE_MAX>,
    conn: &GattConnection<'_, '_, P>,
    server: &Server<'_>,
    state: &mut BuddyState,
    ui: &mut UiState,
    flash: &mut BondFlash,
    storage_range: Range<u32>,
    cache: &mut NoCache,
    bond_buffer: &mut [u8],
    stored_bond: &mut Option<BondInformation>,
    active_name: &mut HString<DEVICE_NAME_MAX>,
    volume_mgr: &'a cardputer_rs::sdcard::SdVolumeManager<'a>,
    transfer: &mut CharacterTransfer,
    character: &mut CharacterPack,
    battery: BatteryReading,
    display: &mut D,
    tx_buf: &mut [u8],
) where
    D: DrawTarget<Color = Rgb565>,
    P: PacketPool,
{
    for &b in bytes {
        if b == b'\n' || b == b'\r' {
            if !rx_line.is_empty() {
                handle_line(
                    rx_line.as_slice(),
                    conn,
                    server,
                    state,
                    ui,
                    flash,
                    storage_range.clone(),
                    cache,
                    bond_buffer,
                    stored_bond,
                    active_name,
                    volume_mgr,
                    transfer,
                    character,
                    battery,
                    display,
                    tx_buf,
                )
                .await;
                rx_line.clear();
            }
            continue;
        }
        if rx_line.push(b).is_err() {
            warn!("dropping oversized json line len>={}", RX_LINE_MAX);
            rx_line.clear();
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "line handler has one-shot command side effects"
)]
async fn handle_line<'a, D, P>(
    line: &[u8],
    conn: &GattConnection<'_, '_, P>,
    server: &Server<'_>,
    state: &mut BuddyState,
    ui: &mut UiState,
    flash: &mut BondFlash,
    storage_range: Range<u32>,
    cache: &mut NoCache,
    bond_buffer: &mut [u8],
    stored_bond: &mut Option<BondInformation>,
    active_name: &mut HString<DEVICE_NAME_MAX>,
    volume_mgr: &'a cardputer_rs::sdcard::SdVolumeManager<'a>,
    transfer: &mut CharacterTransfer,
    character: &mut CharacterPack,
    battery: BatteryReading,
    display: &mut D,
    tx_buf: &mut [u8],
) where
    D: DrawTarget<Color = Rgb565>,
    P: PacketPool,
{
    let Ok((incoming, _used)) = from_slice::<IncomingLine>(line) else {
        let preview_len = core::cmp::min(line.len(), 96);
        let preview = core::str::from_utf8(&line[..preview_len]).unwrap_or("<non-utf8>");
        if let Ok((lite, _used)) = from_slice::<IncomingLineLite>(line) {
            let msg_len = lite.msg.as_ref().map(|s| s.len()).unwrap_or(0);
            let has_entries = from_slice::<IncomingEntriesProbe>(line)
                .ok()
                .and_then(|(probe, _)| probe.entries.map(|entries| entries.len()))
                .map(|len| len as u32);
            warn!(
                "json parse field overflow total={:?} running={:?} waiting={:?} completed={:?} tokens={:?} tokens_today={:?} msg_len={} entries={:?}",
                lite.total,
                lite.running,
                lite.waiting,
                lite.completed,
                lite.tokens,
                lite.tokens_today,
                msg_len,
                has_entries,
            );
        }
        warn!("json parse failed len={} preview={}", line.len(), preview);
        return;
    };

    if let Some(cmd) = incoming.cmd.as_ref() {
        match cmd.as_str() {
            "status" => {
                let status = StatusAck {
                    ack: "status",
                    ok: true,
                    data: StatusData {
                        name: active_name.as_str(),
                        owner: state.owner.as_str(),
                        sec: conn
                            .raw()
                            .security_level()
                            .map(|lvl| lvl.encrypted())
                            .unwrap_or(false),
                        bat: StatusBat {
                            pct: battery.percent,
                            mv: battery.battery_mv,
                            ma: Some(battery.current_ma),
                            usb: battery.usb,
                        },
                        sys: StatusSys {
                            up: Instant::now().as_secs() as u32,
                            heap: esp_alloc::HEAP.free() as u32,
                            fs_free: None,
                            fs_total: None,
                        },
                        stats: StatusStats {
                            appr: state.stats.approvals,
                            deny: state.stats.denials,
                            vel: state.median_velocity(),
                            nap: state.stats.nap_seconds,
                            lvl: state.stats.level,
                        },
                    },
                };
                let _ = send_json(conn, server, &status, tx_buf).await;
            }
            "owner" => {
                state.apply(incoming);
                if let Err(err) = store_record(
                    flash,
                    storage_range.clone(),
                    cache,
                    bond_buffer,
                    OWNER_FLASH_KEY,
                    &StoredTextRecord::Text(state.owner.clone()),
                )
                .await
                {
                    warn!("failed to store owner: {:?}", err);
                }
                let ack = Ack {
                    ack: "owner",
                    ok: true,
                    n: 0,
                };
                let _ = send_json(conn, server, &ack, tx_buf).await;
            }
            "name" => {
                if let Some(name) = incoming.name.as_ref() {
                    active_name.clear();
                    let _ = active_name.push_str(name.as_str());
                    state.pet_name = active_name.clone();
                    character.display_name = active_name.clone();
                    if let Err(err) = store_record(
                        flash,
                        storage_range.clone(),
                        cache,
                        bond_buffer,
                        NAME_FLASH_KEY,
                        &StoredTextRecord::Text(active_name.clone()),
                    )
                    .await
                    {
                        warn!("failed to store name: {:?}", err);
                    }
                }
                let ack = Ack {
                    ack: "name",
                    ok: true,
                    n: 0,
                };
                let _ = send_json(conn, server, &ack, tx_buf).await;
            }
            "char_begin" => {
                transfer.total = incoming.total.unwrap_or(0);
                let ok = begin_transfer(
                    volume_mgr,
                    transfer,
                    incoming.name.as_deref().unwrap_or("buddy"),
                    (!character.folder.is_empty()).then_some(character.folder.as_str()),
                );
                let ack = Ack {
                    ack: "char_begin",
                    ok,
                    n: transfer.total,
                };
                let _ = send_json(conn, server, &ack, tx_buf).await;
            }
            "file" => {
                let ok = if let Some(path) = incoming.path.as_deref() {
                    open_transfer_file(volume_mgr, transfer, path, incoming.size.unwrap_or(0))
                } else {
                    false
                };
                let ack = Ack {
                    ack: "file",
                    ok,
                    n: transfer.written,
                };
                let _ = send_json(conn, server, &ack, tx_buf).await;
            }
            "chunk" => {
                let ok = if let Some(data) = incoming.d.as_deref() {
                    append_transfer_chunk(volume_mgr, transfer, data.as_bytes())
                } else {
                    false
                };
                let ack = Ack {
                    ack: "chunk",
                    ok,
                    n: transfer.written,
                };
                let _ = send_json(conn, server, &ack, tx_buf).await;
            }
            "file_end" => {
                let ok = transfer.expected == 0 || transfer.written == transfer.expected;
                let ack = Ack {
                    ack: "file_end",
                    ok,
                    n: transfer.written,
                };
                let _ = send_json(conn, server, &ack, tx_buf).await;
            }
            "char_end" => match finalize_transfer(volume_mgr, transfer) {
                Ok(installed) => {
                    *character = installed.pack;
                    active_name.clear();
                    let _ = active_name.push_str(installed.display_name.as_str());
                    state.pet_name = active_name.clone();
                    character.display_name = active_name.clone();
                    if let Err(err) = store_record(
                        flash,
                        storage_range.clone(),
                        cache,
                        bond_buffer,
                        NAME_FLASH_KEY,
                        &StoredTextRecord::Text(active_name.clone()),
                    )
                    .await
                    {
                        warn!("failed to store name: {:?}", err);
                    }
                    if let Err(err) = store_record(
                        flash,
                        storage_range.clone(),
                        cache,
                        bond_buffer,
                        CHAR_FLASH_KEY,
                        &StoredTextRecord::Text(installed.folder),
                    )
                    .await
                    {
                        warn!("failed to store character folder: {:?}", err);
                    }
                    let ack = Ack {
                        ack: "char_end",
                        ok: true,
                        n: installed.total_written,
                    };
                    let _ = send_json(conn, server, &ack, tx_buf).await;
                }
                Err(FinalizeInstallError::Incomplete) => {
                    warn!("character install incomplete");
                    let ack = Ack {
                        ack: "char_end",
                        ok: false,
                        n: transfer.total_written,
                    };
                    let _ = send_json(conn, server, &ack, tx_buf).await;
                }
                Err(FinalizeInstallError::InvalidManifest | FinalizeInstallError::Inactive) => {
                    warn!("character install invalid");
                    let ack = Ack {
                        ack: "char_end",
                        ok: false,
                        n: transfer.total_written,
                    };
                    let _ = send_json(conn, server, &ack, tx_buf).await;
                }
            },
            "unpair" => {
                *stored_bond = None;
                if let Err(err) =
                    clear_bond(flash, storage_range, cache, bond_buffer, BOND_FLASH_KEY).await
                {
                    warn!("failed to clear bond: {:?}", err);
                }
                let ack = Ack {
                    ack: "unpair",
                    ok: true,
                    n: 0,
                };
                let _ = send_json(conn, server, &ack, tx_buf).await;
            }
            _ => {}
        }
    } else {
        let prev_prompt = state.prompt.as_ref().map(|p| p.id.clone());
        state.apply(incoming);
        if state.prompt.as_ref().map(|p| p.id.clone()) != prev_prompt {
            ui.response_sent = false;
        }
    }

    let _ = draw_dynamic_ui(
        display,
        state,
        transfer,
        character,
        ui.clone(),
        battery,
        active_name.as_str(),
    );
}

async fn send_json<T: Serialize, P: PacketPool>(
    conn: &GattConnection<'_, '_, P>,
    server: &Server<'_>,
    value: &T,
    tx_buf: &mut [u8],
) -> Result<(), Error> {
    let used = json_to_slice(value, tx_buf).map_err(|_| Error::InvalidValue)?;
    let line_len = used;
    if line_len + 1 > tx_buf.len() {
        return Err(Error::InvalidValue);
    }
    tx_buf[line_len] = b'\n';
    send_bytes(conn, server, &tx_buf[..line_len + 1]).await
}

async fn send_bytes<P: PacketPool>(
    conn: &GattConnection<'_, '_, P>,
    server: &Server<'_>,
    bytes: &[u8],
) -> Result<(), Error> {
    let mtu_chunk = usize::from(conn.raw().att_mtu().saturating_sub(3)).min(BLE_VALUE_MAX);
    let mut sent = 0;
    while sent < bytes.len() {
        let take = core::cmp::min(mtu_chunk, bytes.len() - sent);
        let chunk = GattBytes::<BLE_VALUE_MAX>::from_slice(&bytes[sent..sent + take])
            .map_err(|_| Error::InvalidValue)?;
        server.nus.tx.notify(conn, &chunk).await?;
        sent += take;
        Timer::after(Duration::from_millis(4)).await;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum CharacterMood {
    Sleep = 0,
    Idle = 1,
    Busy = 2,
    Attention = 3,
    Celebrate = 4,
    Dizzy = 5,
    Heart = 6,
}

fn current_mood(state: &BuddyState, ui: UiState) -> CharacterMood {
    if let (Some(until), Some(mood)) = (state.reaction_until, state.reaction_mood) {
        let now = Instant::now();
        if now < until {
            return mood;
        }
    }
    if !ui.connected {
        CharacterMood::Sleep
    } else if state.prompt.is_some() && !ui.response_sent {
        CharacterMood::Attention
    } else if state.running > 0 {
        CharacterMood::Busy
    } else if state.completed {
        CharacterMood::Celebrate
    } else {
        CharacterMood::Idle
    }
}

fn mood_face(mood: CharacterMood) -> &'static str {
    match mood {
        CharacterMood::Sleep => "zZ",
        CharacterMood::Idle => "^_^",
        CharacterMood::Busy => ">_<",
        CharacterMood::Attention => "o_o",
        CharacterMood::Celebrate => "\\o/",
        CharacterMood::Dizzy => "@_@",
        CharacterMood::Heart => "<3",
    }
}

fn current_text_frame<'a>(character: &'a CharacterPack, mood: CharacterMood) -> Option<&'a str> {
    let state = &character.text_states[mood as usize];
    if state.frames.is_empty() {
        return None;
    }
    let delay = u64::from(state.delay_ms.max(80));
    let idx = ((Instant::now().as_millis() / delay) as usize) % state.frames.len();
    state.frames.get(idx).map(|s| s.as_str())
}

fn draw_character_panel<D>(
    canvas: &mut D,
    state: &BuddyState,
    ui: UiState,
    character: &CharacterPack,
) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let outer = Rectangle::new(Point::new(0, 18), Size::new(70, 90));
    outer
        .into_styled(
            PrimitiveStyleBuilder::new()
                .stroke_color(character.body)
                .stroke_width(1)
                .fill_color(character.bg)
                .build(),
        )
        .draw(canvas)?;
    Circle::new(Point::new(10, 28), 50)
        .into_styled(PrimitiveStyle::with_fill(character.body))
        .draw(canvas)?;
    Circle::new(Point::new(23, 45), 4)
        .into_styled(PrimitiveStyle::with_fill(character.ink))
        .draw(canvas)?;
    Circle::new(Point::new(43, 45), 4)
        .into_styled(PrimitiveStyle::with_fill(character.ink))
        .draw(canvas)?;
    Rectangle::new(Point::new(24, 62), Size::new(18, 3))
        .into_styled(PrimitiveStyle::with_fill(character.ink))
        .draw(canvas)?;

    let mood = current_mood(state, ui);
    let big = MonoTextStyle::new(&FONT_10X20, character.text);
    let body = MonoTextStyle::new(&FONT_6X10, character.text);
    let dim = MonoTextStyle::new(&FONT_6X10, character.text_dim);

    if let Some(frame) = current_text_frame(character, mood) {
        let _ = Text::new(frame, Point::new(11, 56), big).draw(canvas);
    } else {
        let _ = Text::new(mood_face(mood), Point::new(17, 57), body).draw(canvas);
    }
    let label = if character.display_name.is_empty() {
        "Buddy"
    } else {
        character.display_name.as_str()
    };
    let mut title_top = 82;
    if !state.owner.is_empty() {
        let mut owner_line = HString::<32>::new();
        let _ = write!(owner_line, "{}'s", state.owner.as_str());
        let wrapped = wrap_lines(owner_line.as_str(), 9, 2);
        for (idx, row) in wrapped.iter().enumerate() {
            let _ =
                Text::new(row.as_str(), Point::new(6, 76 + (idx as i32 * 10)), dim).draw(canvas);
        }
        title_top = 76 + (wrapped.len() as i32 * 10) + 2;
    }
    let name_rows = wrap_lines(label, 10, 2);
    for (idx, row) in name_rows.iter().enumerate() {
        let _ = Text::new(
            row.as_str(),
            Point::new(6, title_top + (idx as i32 * 10)),
            body,
        )
        .draw(canvas);
    }
    let state_label = match mood {
        CharacterMood::Sleep => "sleep",
        CharacterMood::Idle => "idle",
        CharacterMood::Busy => "busy",
        CharacterMood::Attention => "attention",
        CharacterMood::Celebrate => "celebrate",
        CharacterMood::Dizzy => "dizzy",
        CharacterMood::Heart => "heart",
    };
    let _ = Text::new(state_label, Point::new(6, 98), dim).draw(canvas);
    Ok(())
}

async fn advertise<'values, 'server, C: Controller>(
    name: &'values str,
    peripheral: &mut Peripheral<'values, C, DefaultPacketPool>,
    server: &'server Server<'values>,
) -> Result<GattConnection<'values, 'server, DefaultPacketPool>, BleHostError<C::Error>> {
    let mut advertiser_data = [0u8; 31];
    let adv_len = AdStructure::encode_slice(
        &[
            AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED),
            AdStructure::CompleteLocalName(name.as_bytes()),
        ],
        &mut advertiser_data,
    )?;

    let advertiser = peripheral
        .advertise(
            &Default::default(),
            Advertisement::ConnectableScannableUndirected {
                adv_data: &advertiser_data[..adv_len],
                scan_data: &[],
            },
        )
        .await?;
    info!("buddy advertising");
    Ok(advertiser.accept().await?.with_attribute_server(server)?)
}

fn draw_static_ui<D>(display: &mut D) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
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
    Ok(())
}

fn draw_dynamic_ui<D>(
    display: &mut D,
    state: &BuddyState,
    transfer: &CharacterTransfer,
    character: &CharacterPack,
    ui: UiState,
    battery: BatteryReading,
    device_name: &str,
) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let pixels = unsafe { &mut *core::ptr::addr_of_mut!(DYNAMIC_FB) };
    let mut canvas = FrameBuffer::new(pixels, DYNAMIC_FB_W, DYNAMIC_FB_H);
    let title = MonoTextStyle::new(&FONT_10X20, Rgb565::WHITE);
    let body = MonoTextStyle::new(&FONT_6X10, Rgb565::new(20, 56, 31));
    let dim = MonoTextStyle::new(&FONT_6X10, Rgb565::new(16, 28, 20));
    let hot = MonoTextStyle::new(&FONT_6X10, Rgb565::new(31, 16, 8));
    let left = 78;
    let content_chars = 22;

    let _ = canvas.clear(PANEL_BG);

    if let Some(passkey) = ui.passkey.as_ref() {
        let _ = Text::new("Pair on desktop", Point::new(0, 14), body).draw(&mut canvas);
        let _ = Text::new(passkey.as_str(), Point::new(0, 42), title).draw(&mut canvas);
        let _ = Text::new("Enter this code on Claude", Point::new(0, 64), dim).draw(&mut canvas);
        return display.fill_contiguous(&DYNAMIC_RECT, canvas.pixels.iter().copied());
    }

    if let Some(prompt) = &state.prompt {
        if !ui.response_sent {
            let _ = Text::new("Approval Needed", Point::new(0, 14), title).draw(&mut canvas);
            let _ = Text::new(prompt.tool.as_str(), Point::new(0, 32), hot).draw(&mut canvas);
            let wrapped = wrap_lines(prompt.hint.as_str(), 28, 4);
            for (idx, line) in wrapped.iter().enumerate() {
                let _ = Text::new(line.as_str(), Point::new(0, 48 + (idx as i32 * 11)), body)
                    .draw(&mut canvas);
            }
            let _ = Text::new("Enter approve", Point::new(0, 100), body).draw(&mut canvas);
            let _ = Text::new("Backspace deny", Point::new(110, 100), hot).draw(&mut canvas);
            return display.fill_contiguous(&DYNAMIC_RECT, canvas.pixels.iter().copied());
        }
    }

    let _ = draw_character_panel(&mut canvas, state, ui.clone(), character);

    let mut line = HString::<64>::new();
    let status = if ui.paired {
        "SEC"
    } else if ui.connected {
        "LINK"
    } else {
        "IDLE"
    };
    let page = match ui.page {
        UiPage::Summary => "SUM",
        UiPage::Transcript => "LOG",
        UiPage::Claude => "AI",
        UiPage::Device => "DEV",
        UiPage::Bluetooth => "BLE",
    };
    let _ = write!(line, "{} {} {}%", page, status, battery.percent);
    let _ = Text::new(line.as_str(), Point::new(left, 10), body).draw(&mut canvas);
    if let Some((hh, mm)) = state.local_clock_hm() {
        line.clear();
        let _ = write!(line, "{:02}:{:02}", hh, mm);
        let _ = Text::new(line.as_str(), Point::new(184, 10), dim).draw(&mut canvas);
    }

    match ui.page {
        UiPage::Summary => {
            line.clear();
            let _ = write!(
                line,
                "run {} wait {} total {}",
                state.running, state.waiting, state.total
            );
            let _ = Text::new(
                fit_text(line.as_str(), content_chars).as_str(),
                Point::new(left, 24),
                dim,
            )
            .draw(&mut canvas);
            let summary = if state.connected() {
                state.msg.as_str()
            } else {
                "No Claude connected"
            };
            let summary_rows = wrap_lines(summary, content_chars, 2);
            for (idx, row) in summary_rows.iter().enumerate() {
                let _ = Text::new(row.as_str(), Point::new(left, 38 + (idx as i32 * 10)), body)
                    .draw(&mut canvas);
            }
            line.clear();
            let _ = write!(
                line,
                "owner {} tok {}",
                state.owner.as_str(),
                state.tokens_today
            );
            let _ = Text::new(
                fit_text(line.as_str(), content_chars).as_str(),
                Point::new(left, 60),
                dim,
            )
            .draw(&mut canvas);
            if let Some(prompt) = &state.prompt {
                let _ = Text::new(
                    fit_text(prompt.tool.as_str(), content_chars).as_str(),
                    Point::new(left, 74),
                    hot,
                )
                .draw(&mut canvas);
                line.clear();
                let _ = write!(line, "waiting {}s", state.prompt_wait_seconds());
                let _ = Text::new(line.as_str(), Point::new(left, 86), dim).draw(&mut canvas);
            } else {
                let wrapped = wrap_lines(state.last_turn_summary.as_str(), content_chars, 3);
                for (idx, row) in wrapped.iter().enumerate() {
                    let _ = Text::new(row.as_str(), Point::new(left, 74 + (idx as i32 * 10)), dim)
                        .draw(&mut canvas);
                }
            }
            if transfer.active {
                line.clear();
                let _ = write!(
                    line,
                    "xfer {} {}/{}",
                    transfer.path.as_str(),
                    transfer.written,
                    transfer.expected
                );
                let _ = Text::new(
                    fit_text(line.as_str(), content_chars).as_str(),
                    Point::new(left, 104),
                    body,
                )
                .draw(&mut canvas);
            }
        }
        UiPage::Transcript => {
            let visible = 6usize;
            let max_scroll = state.entries.len().saturating_sub(visible);
            let scroll = core::cmp::min(ui.entry_scroll, max_scroll);
            for idx in 0..visible {
                if let Some(entry) = state.entries.get(scroll + idx) {
                    let _ = Text::new(
                        fit_text(entry.as_str(), content_chars).as_str(),
                        Point::new(left, 24 + (idx as i32 * 13)),
                        body,
                    )
                    .draw(&mut canvas);
                }
            }
            line.clear();
            let _ = write!(
                line,
                "linegen {}  {}/{}",
                state.line_gen,
                scroll + 1,
                state.entries.len().max(1)
            );
            let _ = Text::new(
                fit_text(line.as_str(), content_chars).as_str(),
                Point::new(left, 108),
                dim,
            )
            .draw(&mut canvas);
        }
        UiPage::Claude => {
            line.clear();
            let _ = write!(line, "sessions {}", state.total);
            let _ = Text::new(line.as_str(), Point::new(left, 24), body).draw(&mut canvas);
            line.clear();
            let _ = write!(line, "running {} waiting {}", state.running, state.waiting);
            let _ = Text::new(
                fit_text(line.as_str(), content_chars).as_str(),
                Point::new(left, 36),
                dim,
            )
            .draw(&mut canvas);
            line.clear();
            let _ = write!(line, "tokens {}", state.tokens);
            let _ = Text::new(
                fit_text(line.as_str(), content_chars).as_str(),
                Point::new(left, 52),
                body,
            )
            .draw(&mut canvas);
            line.clear();
            let _ = write!(line, "today {}", state.tokens_today);
            let _ = Text::new(
                fit_text(line.as_str(), content_chars).as_str(),
                Point::new(left, 64),
                dim,
            )
            .draw(&mut canvas);
            line.clear();
            let _ = write!(
                line,
                "vel {}s lvl {}",
                state.median_velocity(),
                state.stats.level
            );
            let _ = Text::new(
                fit_text(line.as_str(), content_chars).as_str(),
                Point::new(left, 80),
                dim,
            )
            .draw(&mut canvas);
            let _ = Text::new(
                fit_text(state.msg.as_str(), content_chars).as_str(),
                Point::new(left, 96),
                body,
            )
            .draw(&mut canvas);
        }
        UiPage::Device => {
            line.clear();
            let _ = write!(
                line,
                "bat {}mV {}mA",
                battery.battery_mv, battery.current_ma
            );
            let _ = Text::new(
                fit_text(line.as_str(), content_chars).as_str(),
                Point::new(left, 24),
                body,
            )
            .draw(&mut canvas);
            line.clear();
            let _ = write!(line, "usb {}", if battery.usb { "on" } else { "off" });
            let _ = Text::new(
                fit_text(line.as_str(), content_chars).as_str(),
                Point::new(left, 36),
                dim,
            )
            .draw(&mut canvas);
            line.clear();
            let _ = write!(line, "heap {}", esp_alloc::HEAP.free());
            let _ = Text::new(
                fit_text(line.as_str(), content_chars).as_str(),
                Point::new(left, 52),
                body,
            )
            .draw(&mut canvas);
            line.clear();
            let _ = write!(line, "owner {}", state.owner.as_str());
            let _ = Text::new(
                fit_text(line.as_str(), content_chars).as_str(),
                Point::new(left, 64),
                dim,
            )
            .draw(&mut canvas);
            line.clear();
            let _ = write!(
                line,
                "appr {} deny {}",
                state.stats.approvals, state.stats.denials
            );
            let _ = Text::new(
                fit_text(line.as_str(), content_chars).as_str(),
                Point::new(left, 80),
                dim,
            )
            .draw(&mut canvas);
            if transfer.active {
                line.clear();
                let _ = write!(line, "recv {}B/{}B", transfer.total_written, transfer.total);
                let _ = Text::new(
                    fit_text(line.as_str(), content_chars).as_str(),
                    Point::new(left, 96),
                    body,
                )
                .draw(&mut canvas);
            }
        }
        UiPage::Bluetooth => {
            let _ = Text::new(
                fit_text(device_name, content_chars).as_str(),
                Point::new(left, 24),
                body,
            )
            .draw(&mut canvas);
            line.clear();
            let _ = write!(line, "state {}", status);
            let _ = Text::new(
                fit_text(line.as_str(), content_chars).as_str(),
                Point::new(left, 36),
                dim,
            )
            .draw(&mut canvas);
            line.clear();
            let _ = write!(line, "paired {}", if ui.paired { "yes" } else { "no" });
            let _ = Text::new(
                fit_text(line.as_str(), content_chars).as_str(),
                Point::new(left, 48),
                dim,
            )
            .draw(&mut canvas);
            line.clear();
            let _ = write!(line, "owner {}", state.owner.as_str());
            let _ = Text::new(
                fit_text(line.as_str(), content_chars).as_str(),
                Point::new(left, 64),
                dim,
            )
            .draw(&mut canvas);
            if !character.folder.is_empty() {
                line.clear();
                let _ = write!(line, "char {}", character.folder.as_str());
                let _ = Text::new(
                    fit_text(line.as_str(), content_chars).as_str(),
                    Point::new(left, 76),
                    dim,
                )
                .draw(&mut canvas);
            }
            if transfer.active {
                let wrapped = wrap_lines(transfer.last_status.as_str(), content_chars, 3);
                for (idx, row) in wrapped.iter().enumerate() {
                    let _ = Text::new(row.as_str(), Point::new(left, 88 + (idx as i32 * 11)), body)
                        .draw(&mut canvas);
                }
            } else {
                let _ =
                    Text::new("Desktop connected", Point::new(left, 88), body).draw(&mut canvas);
            }
            let _ = Text::new("Left/Right pages", Point::new(left, 108), dim).draw(&mut canvas);
        }
    }

    display.fill_contiguous(&DYNAMIC_RECT, canvas.pixels.iter().copied())
}

fn fit_text(input: &str, width: usize) -> HString<32> {
    let mut out = HString::<32>::new();
    let mut used = 0usize;
    for ch in input.chars() {
        if used >= width {
            break;
        }
        if out.push(ch).is_err() {
            break;
        }
        used += 1;
    }
    if input.chars().count() > width && width >= 2 {
        if !out.is_empty() {
            out.pop();
        }
        let _ = out.push('~');
    }
    out
}

fn wrap_lines(input: &str, width: usize, max_rows: usize) -> HVec<HString<32>, 4> {
    let mut rows = HVec::<HString<32>, 4>::new();
    let mut current = HString::<32>::new();

    for word in input.split_whitespace() {
        let need = if current.is_empty() {
            word.len()
        } else {
            word.len() + 1
        };
        if current.len() + need > width {
            if rows.push(current.clone()).is_err() {
                return rows;
            }
            current.clear();
            if rows.len() >= max_rows {
                return rows;
            }
        }
        if !current.is_empty() {
            let _ = current.push(' ');
        }
        for ch in word.chars() {
            if current.push(ch).is_err() {
                break;
            }
        }
    }

    if !current.is_empty() && rows.len() < max_rows {
        let _ = rows.push(current);
    }
    rows
}
