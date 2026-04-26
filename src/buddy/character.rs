use core::fmt::Write;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::RgbColor;
use embedded_sdmmc::Mode as FileMode;
use heapless::{String, Vec};
use serde::Deserialize;
use serde_json_core::de::from_slice;

use crate::sdcard::SdVolumeManager;

pub const DEFAULT_CHARACTER_NAME: &str = "buddy";
pub const DEFAULT_CHARACTER_MANIFEST: &str = r##"{
  "name":"Buddy",
  "mode":"text",
  "colors":{
    "body":"#4D8B31",
    "bg":"#000000",
    "text":"#F6FAD9",
    "textDim":"#8EA27A",
    "ink":"#081005"
  },
  "states":{
    "sleep":{"frames":["-_-","u_u"],"delay":700},
    "idle":{"frames":["^_^","^.^","^_^"],"delay":360},
    "busy":{"frames":[">_<",">o<",">_<"],"delay":140},
    "attention":{"frames":["o_o","O_O","o_o"],"delay":180},
    "celebrate":{"frames":["\\o/","*_*","\\o/"],"delay":160},
    "dizzy":{"frames":["@_@","x_x"],"delay":220},
    "heart":{"frames":["<3","<3<"],"delay":180}
  }
}"##;

pub const DEVICE_NAME_MAX: usize = 24;
pub const XFER_NAME_MAX: usize = 24;
pub const XFER_PATH_MAX: usize = 32;
pub const BASE64_BUF_MAX: usize = 384;
pub const MANIFEST_BUF_MAX: usize = 512;

type HString<const N: usize> = String<N>;
type HVec<T, const N: usize> = Vec<T, N>;

#[derive(Clone, Default, Deserialize)]
struct ManifestMetaWire {
    #[serde(default)]
    name: Option<HString<DEVICE_NAME_MAX>>,
    #[serde(default)]
    mode: Option<HString<8>>,
    #[serde(default)]
    colors: ManifestColorsWire,
}

#[derive(Clone, Default, Deserialize)]
struct ManifestColorsWire {
    #[serde(default)]
    body: HString<8>,
    #[serde(default)]
    bg: HString<8>,
    #[serde(default)]
    text: HString<8>,
    #[serde(default, rename = "textDim")]
    text_dim: HString<8>,
    #[serde(default)]
    ink: HString<8>,
}

#[derive(Clone, Default, Deserialize)]
struct ManifestTextStateWire {
    #[serde(default)]
    frames: HVec<HString<20>, 8>,
    delay: Option<u16>,
}

#[derive(Clone, Default, Deserialize)]
struct ManifestTextStatesWire {
    #[serde(default)]
    sleep: Option<ManifestTextStateWire>,
    #[serde(default)]
    idle: Option<ManifestTextStateWire>,
    #[serde(default)]
    busy: Option<ManifestTextStateWire>,
    #[serde(default)]
    attention: Option<ManifestTextStateWire>,
    #[serde(default)]
    celebrate: Option<ManifestTextStateWire>,
    #[serde(default)]
    dizzy: Option<ManifestTextStateWire>,
    #[serde(default)]
    heart: Option<ManifestTextStateWire>,
}

#[derive(Clone, Default, Deserialize)]
struct ManifestTextWire {
    #[serde(default)]
    states: ManifestTextStatesWire,
}

#[derive(Clone, Default)]
pub struct CharacterTextState {
    pub frames: HVec<HString<20>, 8>,
    pub delay_ms: u16,
}

#[derive(Clone)]
pub struct CharacterPack {
    pub folder: HString<XFER_NAME_MAX>,
    pub display_name: HString<DEVICE_NAME_MAX>,
    pub mode_text: bool,
    pub body: Rgb565,
    pub bg: Rgb565,
    pub text: Rgb565,
    pub text_dim: Rgb565,
    pub ink: Rgb565,
    pub text_states: [CharacterTextState; 7],
}

impl Default for CharacterPack {
    fn default() -> Self {
        Self {
            folder: HString::new(),
            display_name: HString::new(),
            mode_text: false,
            body: Rgb565::new(12, 32, 8),
            bg: Rgb565::new(0, 0, 0),
            text: Rgb565::WHITE,
            text_dim: Rgb565::new(16, 28, 20),
            ink: Rgb565::BLACK,
            text_states: core::array::from_fn(|_| CharacterTextState::default()),
        }
    }
}

#[derive(Clone, Default)]
pub struct CharacterTransfer {
    pub active: bool,
    pub char_name: HString<XFER_NAME_MAX>,
    pub install_folder: HString<XFER_NAME_MAX>,
    pub path: HString<XFER_PATH_MAX>,
    pub expected: u32,
    pub written: u32,
    pub total: u32,
    pub total_written: u32,
    pub last_status: HString<48>,
}

pub struct InstalledCharacter {
    pub folder: HString<XFER_NAME_MAX>,
    pub display_name: HString<DEVICE_NAME_MAX>,
    pub pack: CharacterPack,
    pub total_written: u32,
}

pub enum FinalizeInstallError {
    Inactive,
    Incomplete,
    InvalidManifest,
}

pub fn ensure_default_character<'a>(volume_mgr: &'a SdVolumeManager<'a>) -> bool {
    if load_character_pack(volume_mgr, DEFAULT_CHARACTER_NAME).is_some() {
        return true;
    }
    write_character_file(
        volume_mgr,
        DEFAULT_CHARACTER_NAME,
        "manifest.json",
        DEFAULT_CHARACTER_MANIFEST.as_bytes(),
    )
}

pub fn begin_transfer<'a>(
    volume_mgr: &'a SdVolumeManager<'a>,
    transfer: &mut CharacterTransfer,
    name: &str,
    active_folder: Option<&str>,
) -> bool {
    transfer.char_name = sanitize_name(name);
    transfer.install_folder = stage_folder(transfer.char_name.as_str(), active_folder);
    if !ensure_character_dir(volume_mgr, transfer.install_folder.as_str()) {
        return false;
    }
    transfer.active = true;
    transfer.path.clear();
    transfer.expected = 0;
    transfer.written = 0;
    transfer.total_written = 0;
    transfer.last_status.clear();
    let _ = write!(transfer.last_status, "recv {}", transfer.char_name.as_str());
    true
}

pub fn open_transfer_file<'a>(
    volume_mgr: &'a SdVolumeManager<'a>,
    transfer: &mut CharacterTransfer,
    path: &str,
    size: u32,
) -> bool {
    if !transfer.active
        || !valid_transfer_path(path)
        || !ensure_character_dir(volume_mgr, transfer.install_folder.as_str())
    {
        return false;
    }
    let volume = crate::sdcard::open_volume0(volume_mgr);
    let root = match volume.open_root_dir() {
        Ok(root) => root,
        Err(_) => return false,
    };
    let buddy = match root.open_dir("BUDDY") {
        Ok(dir) => dir,
        Err(_) => return false,
    };
    let character_dir = match buddy.open_dir(transfer.install_folder.as_str()) {
        Ok(dir) => dir,
        Err(_) => return false,
    };
    match character_dir.open_file_in_dir(path, FileMode::ReadWriteCreateOrTruncate) {
        Ok(file) => {
            let _ = file.close();
            transfer.path.clear();
            let _ = transfer.path.push_str(path);
            transfer.expected = size;
            transfer.written = 0;
            true
        }
        Err(_) => false,
    }
}

pub fn append_transfer_chunk<'a>(
    volume_mgr: &'a SdVolumeManager<'a>,
    transfer: &mut CharacterTransfer,
    encoded: &[u8],
) -> bool {
    if !transfer.active || transfer.path.is_empty() {
        return false;
    }
    let mut decoded = [0u8; BASE64_BUF_MAX];
    let Ok(written) = BASE64.decode_slice(encoded, &mut decoded) else {
        return false;
    };
    let volume = crate::sdcard::open_volume0(volume_mgr);
    let root = match volume.open_root_dir() {
        Ok(root) => root,
        Err(_) => return false,
    };
    let buddy = match root.open_dir("BUDDY") {
        Ok(dir) => dir,
        Err(_) => return false,
    };
    let character_dir = match buddy.open_dir(transfer.install_folder.as_str()) {
        Ok(dir) => dir,
        Err(_) => return false,
    };
    match character_dir.open_file_in_dir(transfer.path.as_str(), FileMode::ReadWriteCreateOrAppend)
    {
        Ok(file) => {
            if file.write(&decoded[..written]).is_err()
                || file.flush().is_err()
                || file.close().is_err()
            {
                return false;
            }
            transfer.written = transfer.written.saturating_add(written as u32);
            transfer.total_written = transfer.total_written.saturating_add(written as u32);
            transfer.last_status.clear();
            let _ = write!(
                transfer.last_status,
                "{}/{} {}B",
                transfer.char_name.as_str(),
                transfer.path.as_str(),
                transfer.total_written
            );
            true
        }
        Err(_) => false,
    }
}

pub fn finalize_transfer<'a>(
    volume_mgr: &'a SdVolumeManager<'a>,
    transfer: &mut CharacterTransfer,
) -> Result<InstalledCharacter, FinalizeInstallError> {
    if !transfer.active {
        return Err(FinalizeInstallError::Inactive);
    }
    if transfer.total != 0 && transfer.total_written != transfer.total {
        return Err(FinalizeInstallError::Incomplete);
    }
    let pack = load_character_pack(volume_mgr, transfer.install_folder.as_str())
        .ok_or(FinalizeInstallError::InvalidManifest)?;
    let display_name = if pack.display_name.is_empty() {
        transfer.char_name.clone()
    } else {
        pack.display_name.clone()
    };
    transfer.active = false;
    transfer.last_status.clear();
    let _ = write!(transfer.last_status, "installed {}", display_name.as_str());
    Ok(InstalledCharacter {
        folder: transfer.install_folder.clone(),
        display_name,
        pack,
        total_written: transfer.total_written,
    })
}

pub fn load_character_pack<'a>(
    volume_mgr: &'a SdVolumeManager<'a>,
    folder: &str,
) -> Option<CharacterPack> {
    let buf = read_manifest_bytes(volume_mgr, folder)?;
    let (meta, _) = from_slice::<ManifestMetaWire>(&buf).ok()?;
    let mut pack = CharacterPack {
        folder: sanitize_name(folder),
        display_name: meta.name.unwrap_or_else(|| sanitize_name(folder)),
        mode_text: meta.mode.as_deref() == Some("text"),
        body: parse_hex_rgb565(meta.colors.body.as_str(), Rgb565::new(12, 32, 8)),
        bg: parse_hex_rgb565(meta.colors.bg.as_str(), Rgb565::BLACK),
        text: parse_hex_rgb565(meta.colors.text.as_str(), Rgb565::WHITE),
        text_dim: parse_hex_rgb565(meta.colors.text_dim.as_str(), Rgb565::new(16, 28, 20)),
        ink: parse_hex_rgb565(meta.colors.ink.as_str(), Rgb565::BLACK),
        ..Default::default()
    };
    if pack.mode_text {
        if let Ok((text_manifest, _)) = from_slice::<ManifestTextWire>(&buf) {
            let source = [
                text_manifest.states.sleep,
                text_manifest.states.idle,
                text_manifest.states.busy,
                text_manifest.states.attention,
                text_manifest.states.celebrate,
                text_manifest.states.dizzy,
                text_manifest.states.heart,
            ];
            for (idx, maybe_state) in source.into_iter().enumerate() {
                if let Some(state) = maybe_state {
                    pack.text_states[idx].frames = state.frames;
                    pack.text_states[idx].delay_ms = state.delay.unwrap_or(200);
                }
            }
        }
    }
    Some(pack)
}

fn sanitize_name<const N: usize>(src: &str) -> HString<N> {
    let mut out = HString::<N>::new();
    for ch in src.chars() {
        if ch != '"' && ch != '\\' && !ch.is_control() {
            let _ = out.push(ch);
        }
    }
    out
}

fn parse_hex_rgb565(src: &str, fallback: Rgb565) -> Rgb565 {
    let hex = src.strip_prefix('#').unwrap_or(src);
    if hex.len() != 6 {
        return fallback;
    }
    let Ok(rgb) = u32::from_str_radix(hex, 16) else {
        return fallback;
    };
    Rgb565::new(
        ((rgb >> 19) & 0x1F) as u8,
        ((rgb >> 10) & 0x3F) as u8,
        ((rgb >> 3) & 0x1F) as u8,
    )
}

fn valid_transfer_path(path: &str) -> bool {
    !path.is_empty() && !path.starts_with('/') && !path.contains("..") && !path.contains('/')
}

fn stage_folder(base: &str, active_folder: Option<&str>) -> HString<XFER_NAME_MAX> {
    let suffix = if active_folder.is_some_and(|folder| folder.ends_with("~0")) {
        "~1"
    } else {
        "~0"
    };
    let keep = XFER_NAME_MAX.saturating_sub(suffix.len());
    let mut folder = HString::<XFER_NAME_MAX>::new();
    for ch in base.chars() {
        if folder.len() >= keep {
            break;
        }
        let _ = folder.push(ch);
    }
    let _ = folder.push_str(suffix);
    folder
}

fn ensure_buddy_dir<'a>(volume_mgr: &'a SdVolumeManager<'a>) -> bool {
    let volume = crate::sdcard::open_volume0(volume_mgr);
    let root = match volume.open_root_dir() {
        Ok(root) => root,
        Err(_) => return false,
    };
    let _ = root.make_dir_in_dir("BUDDY");
    true
}

fn ensure_character_dir<'a>(volume_mgr: &'a SdVolumeManager<'a>, folder: &str) -> bool {
    if !ensure_buddy_dir(volume_mgr) {
        return false;
    }
    let volume = crate::sdcard::open_volume0(volume_mgr);
    let root = match volume.open_root_dir() {
        Ok(root) => root,
        Err(_) => return false,
    };
    let buddy = match root.open_dir("BUDDY") {
        Ok(dir) => dir,
        Err(_) => return false,
    };
    let _ = buddy.make_dir_in_dir(folder);
    true
}

fn write_character_file<'a>(
    volume_mgr: &'a SdVolumeManager<'a>,
    folder: &str,
    path: &str,
    bytes: &[u8],
) -> bool {
    if !valid_transfer_path(path) || !ensure_character_dir(volume_mgr, folder) {
        return false;
    }
    let volume = crate::sdcard::open_volume0(volume_mgr);
    let root = match volume.open_root_dir() {
        Ok(root) => root,
        Err(_) => return false,
    };
    let buddy = match root.open_dir("BUDDY") {
        Ok(dir) => dir,
        Err(_) => return false,
    };
    let character_dir = match buddy.open_dir(folder) {
        Ok(dir) => dir,
        Err(_) => return false,
    };
    let file = match character_dir.open_file_in_dir(path, FileMode::ReadWriteCreateOrTruncate) {
        Ok(file) => file,
        Err(_) => return false,
    };
    file.write(bytes).is_ok() && file.flush().is_ok() && file.close().is_ok()
}

fn read_manifest_bytes<'a>(
    volume_mgr: &'a SdVolumeManager<'a>,
    folder: &str,
) -> Option<HVec<u8, MANIFEST_BUF_MAX>> {
    let volume = crate::sdcard::open_volume0(volume_mgr);
    let root = volume.open_root_dir().ok()?;
    let buddy = root.open_dir("BUDDY").ok()?;
    let character_dir = buddy.open_dir(folder).ok()?;
    let file = character_dir
        .open_file_in_dir("manifest.json", FileMode::ReadOnly)
        .ok()?;
    let mut raw = [0u8; MANIFEST_BUF_MAX];
    let read = file.read(&mut raw).ok()?;
    let _ = file.close();
    let mut buf = HVec::<u8, MANIFEST_BUF_MAX>::new();
    let _ = buf.extend_from_slice(&raw[..read]);
    Some(buf)
}
