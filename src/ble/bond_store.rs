use core::ops::Range;

use embassy_embedded_hal::adapter::BlockingAsync;
use esp_storage::FlashStorage;
use postcard::{from_bytes, to_slice};
use sequential_storage::{cache::NoCache, map};
use serde::{Serialize, de::DeserializeOwned};
use trouble_host::prelude::BondInformation;

pub type BondFlash = BlockingAsync<FlashStorage<'static>>;

#[derive(Clone, Serialize, serde::Deserialize)]
struct StoredBondInformation(BondInformation);

#[derive(Clone, Serialize, serde::Deserialize)]
enum StoredBondRecord {
    Empty,
    Bond(StoredBondInformation),
}

pub async fn load_record<T: DeserializeOwned + Clone>(
    flash: &mut BondFlash,
    storage_range: Range<u32>,
    cache: &mut NoCache,
    buffer: &mut [u8],
    key: u8,
) -> Option<T> {
    match map::fetch_item::<u8, &[u8], _>(flash, storage_range, cache, buffer, &key).await {
        Ok(Some(bytes)) => from_bytes::<T>(bytes).ok(),
        _ => None,
    }
}

pub async fn store_record<T: Serialize>(
    flash: &mut BondFlash,
    storage_range: Range<u32>,
    cache: &mut NoCache,
    buffer: &mut [u8],
    key: u8,
    value: &T,
) -> Result<(), sequential_storage::Error<esp_storage::FlashStorageError>> {
    let mut encoded = [0u8; 128];
    let serialized =
        to_slice(value, &mut encoded).map_err(|_| sequential_storage::Error::BufferTooBig)?;
    let serialized: &[u8] = serialized;
    map::store_item(flash, storage_range, cache, buffer, &key, &serialized).await
}

pub async fn load_bond(
    flash: &mut BondFlash,
    storage_range: Range<u32>,
    cache: &mut NoCache,
    buffer: &mut [u8],
    key: u8,
) -> Option<BondInformation> {
    match map::fetch_item::<u8, &[u8], _>(flash, storage_range, cache, buffer, &key).await {
        Ok(Some(bytes)) => match from_bytes::<StoredBondRecord>(bytes) {
            Ok(StoredBondRecord::Bond(StoredBondInformation(bond))) => Some(bond),
            _ => None,
        },
        _ => None,
    }
}

pub async fn save_bond(
    flash: &mut BondFlash,
    storage_range: Range<u32>,
    cache: &mut NoCache,
    buffer: &mut [u8],
    key: u8,
    bond: &BondInformation,
) -> Result<(), sequential_storage::Error<esp_storage::FlashStorageError>> {
    store_record(
        flash,
        storage_range,
        cache,
        buffer,
        key,
        &StoredBondRecord::Bond(StoredBondInformation(bond.clone())),
    )
    .await
}

pub async fn clear_bond(
    flash: &mut BondFlash,
    storage_range: Range<u32>,
    cache: &mut NoCache,
    buffer: &mut [u8],
    key: u8,
) -> Result<(), sequential_storage::Error<esp_storage::FlashStorageError>> {
    store_record(
        flash,
        storage_range,
        cache,
        buffer,
        key,
        &StoredBondRecord::Empty,
    )
    .await
}
