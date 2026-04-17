use core::fmt::Write;

use embassy_time::Instant;
use embedded_sdmmc::{Mode as FileMode, VolumeIdx};
use heapless::String;

use crate::{
    audio::wav_header_pcm_mono_16bit,
    sdcard::{
        FixedTimeSource, MAX_OPEN_DIRS, MAX_OPEN_FILES, MAX_OPEN_VOLUMES, SdFatCard,
        SdVolumeManager,
    },
};

pub const RECORD_SEQ_FILE: &str = "RECSEQ.TXT";
pub const WAV_STAGE_BYTES: usize = 4096;

#[derive(Clone, Copy)]
pub struct SaveStats {
    pub data_bytes: u32,
    pub elapsed_ms: u64,
    pub chunks: usize,
}

pub struct WaveformState<const W: usize> {
    pub waveform: [i16; W],
    pub newest_sample: i16,
    pub peak_abs: i16,
    pub samples_recorded: u64,
}

impl<const W: usize> WaveformState<W> {
    pub fn new() -> Self {
        Self {
            waveform: [0; W],
            newest_sample: 0,
            peak_abs: 1,
            samples_recorded: 0,
        }
    }

    pub fn reset(&mut self) {
        self.waveform.fill(0);
        self.newest_sample = 0;
        self.peak_abs = 1;
        self.samples_recorded = 0;
    }

    pub fn push_samples(&mut self, pcm: &[i16]) {
        for &sample in pcm {
            self.waveform.rotate_left(1);
            self.waveform[W - 1] = sample;
            self.newest_sample = sample;
            self.peak_abs = self.peak_abs.max(sample.saturating_abs());
        }

        self.samples_recorded += pcm.len() as u64;
        self.peak_abs = self.peak_abs.saturating_sub((self.peak_abs / 32).max(1));
        self.peak_abs = self.peak_abs.max(1);
    }

    pub fn elapsed_tenths(&self, sample_rate_hz: u32) -> u64 {
        (self.samples_recorded * 10) / u64::from(sample_rate_hz)
    }
}

pub fn kib_per_s(stats: SaveStats) -> u64 {
    if stats.elapsed_ms == 0 {
        0
    } else {
        ((u64::from(stats.data_bytes) * 1000) / stats.elapsed_ms) / 1024
    }
}

pub fn format_bytes_short(bytes: u32) -> String<16> {
    let mut text = String::<16>::new();

    if bytes < 1024 {
        let _ = write!(text, "{} B", bytes);
    } else if bytes < 1024 * 1024 {
        let whole = bytes / 1024;
        let frac = ((bytes % 1024) * 10) / 1024;
        let _ = write!(text, "{}.{} KiB", whole, frac);
    } else {
        let whole = bytes / (1024 * 1024);
        let frac = ((bytes % (1024 * 1024)) * 10) / (1024 * 1024);
        let _ = write!(text, "{}.{} MiB", whole, frac);
    }

    text
}

pub fn read_current_sequence(volume_mgr: &SdVolumeManager<'_>) -> u32 {
    let volume = volume_mgr
        .open_volume(VolumeIdx(0))
        .expect("failed to open SD volume 0");
    let root_dir = volume
        .open_root_dir()
        .expect("failed to open SD root directory");
    read_next_sequence(&root_dir)
}

pub fn write_current_sequence(volume_mgr: &SdVolumeManager<'_>, next: u32) {
    let volume = volume_mgr
        .open_volume(VolumeIdx(0))
        .expect("failed to open SD volume 0");
    let root_dir = volume
        .open_root_dir()
        .expect("failed to open SD root directory");
    write_next_sequence(&root_dir, next);
}

pub fn build_record_file_name(sequence: u32) -> String<12> {
    let mut name = String::<12>::new();
    let _ = write!(name, "REC{:04}.WAV", sequence % 10_000);
    name
}

pub fn save_pcm_mono_wav(
    volume_mgr: &SdVolumeManager<'_>,
    file_name: &str,
    sample_rate_hz: u32,
    samples: &[i16],
) -> SaveStats {
    let started = Instant::now();
    let volume = volume_mgr
        .open_volume(VolumeIdx(0))
        .expect("failed to reopen SD volume 0");
    let root_dir = volume
        .open_root_dir()
        .expect("failed to reopen SD root directory");
    let wav_file = root_dir
        .open_file_in_dir(file_name, FileMode::ReadWriteCreateOrTruncate)
        .expect("failed to open WAV file");

    let data_bytes = (samples.len() * 2) as u32;
    let header = wav_header_pcm_mono_16bit(sample_rate_hz, data_bytes);
    wav_file.write(&header).expect("failed to write WAV header");

    let mut chunk_bytes = [0u8; WAV_STAGE_BYTES];
    let mut chunks = 0usize;
    for chunk in samples.chunks(chunk_bytes.len() / 2) {
        for (sample, out) in chunk.iter().zip(chunk_bytes.chunks_exact_mut(2)) {
            out.copy_from_slice(&sample.to_le_bytes());
        }
        wav_file
            .write(&chunk_bytes[..chunk.len() * 2])
            .expect("failed to append WAV data");
        chunks += 1;
    }

    wav_file.flush().expect("failed to flush WAV file");
    SaveStats {
        data_bytes,
        elapsed_ms: started.elapsed().as_millis(),
        chunks,
    }
}

pub fn read_next_sequence(
    root_dir: &embedded_sdmmc::Directory<
        '_,
        SdFatCard<'_>,
        FixedTimeSource,
        MAX_OPEN_DIRS,
        MAX_OPEN_FILES,
        MAX_OPEN_VOLUMES,
    >,
) -> u32 {
    let file = match root_dir.open_file_in_dir(RECORD_SEQ_FILE, FileMode::ReadOnly) {
        Ok(file) => file,
        Err(_) => return 1,
    };

    let mut buf = [0u8; 16];
    let len = match file.read(&mut buf) {
        Ok(len) => len,
        Err(_) => return 1,
    };

    parse_decimal_u32(&buf[..len]).unwrap_or(1).max(1)
}

pub fn write_next_sequence(
    root_dir: &embedded_sdmmc::Directory<
        '_,
        SdFatCard<'_>,
        FixedTimeSource,
        MAX_OPEN_DIRS,
        MAX_OPEN_FILES,
        MAX_OPEN_VOLUMES,
    >,
    next: u32,
) {
    let file = root_dir
        .open_file_in_dir(RECORD_SEQ_FILE, FileMode::ReadWriteCreateOrTruncate)
        .expect("failed to open sequence file");
    let mut buf = String::<16>::new();
    let _ = write!(buf, "{}", next);
    file.write(buf.as_bytes())
        .expect("failed to write sequence file");
    file.flush().expect("failed to flush sequence file");
}

fn parse_decimal_u32(bytes: &[u8]) -> Option<u32> {
    let mut value = 0u32;
    let mut seen_digit = false;

    for &byte in bytes {
        if byte.is_ascii_digit() {
            value = value.checked_mul(10)?.checked_add(u32::from(byte - b'0'))?;
            seen_digit = true;
        }
    }

    seen_digit.then_some(value)
}
