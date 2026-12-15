//! Keeps the reader settings in flash, in the `settings` partition from
//! `partitions.csv`.
//!
//! All settings are one item in a `sequential-storage` map, so a power cut
//! while saving leaves either the old or the new settings, never a mix.

use defmt::{info, warn};
use embassy_embedded_hal::adapter::BlockingAsync;
use esp_bootloader_esp_idf::partitions::{
    FlashRegion, NorFlashRegion, PARTITION_TABLE_MAX_LEN, PartitionEntry, read_partition_table,
};
use esp_hal::peripherals::FLASH;
use esp_storage::FlashStorage;
use sequential_storage::cache::{Cache, Uncached};
use sequential_storage::map::{MapConfig, MapStorage, PostcardValue};

use crate::config::ReaderConfig;

const PARTITION_LABEL: &str = "settings";

/// Key of the settings item. The stored format (postcard) doesn't describe
/// itself: use a new key whenever the fields of [`ReaderConfig`] change.
const CONFIG_KEY: u8 = 1;

/// Holds the largest possible item: key, four strings with their lengths and
/// the TLS setting.
/// Word-aligned, or `esp-storage` copies through a 4 KB buffer on the stack.
#[repr(align(4))]
struct ItemBuffer([u8; 320]);

impl ItemBuffer {
    const fn new() -> Self {
        Self([0; 320])
    }
}

impl PostcardValue<'_> for ReaderConfig {}

#[derive(Debug, defmt::Format)]
pub enum StorageError {
    /// The flashed partition table has no usable `settings` partition.
    NoPartition,
    /// Reading or writing failed. Details are in the log.
    Flash,
}

pub struct SettingsStorage {
    flash: FlashStorage<'static>,
}

impl SettingsStorage {
    pub fn new(flash: FLASH<'static>) -> Self {
        Self {
            flash: FlashStorage::new(flash),
        }
    }

    /// Returns the stored settings, or `None` if there are none yet.
    pub async fn load(&mut self) -> Result<Option<ReaderConfig>, StorageError> {
        let mut region = self.region()?;
        let mut map = open(&mut region)?;
        map.fetch_item(&mut ItemBuffer::new().0, &CONFIG_KEY)
            .await
            .map_err(|e| {
                warn!("reading the settings failed: {}", e);
                StorageError::Flash
            })
    }

    /// Stores the settings, replacing earlier ones.
    pub async fn store(&mut self, config: &ReaderConfig) -> Result<(), StorageError> {
        let mut region = self.region()?;
        let mut map = open(&mut region)?;
        let mut buffer = ItemBuffer::new();

        if let Err(e) = map.store_item(&mut buffer.0, &CONFIG_KEY, config).await {
            // Probably leftovers of other firmware in this part of the flash.
            warn!("storing the settings failed, erasing the partition: {}", e);
            map.erase_all().await.map_err(|e| {
                warn!("erasing the settings partition failed: {}", e);
                StorageError::Flash
            })?;
            map.store_item(&mut buffer.0, &CONFIG_KEY, config)
                .await
                .map_err(|e| {
                    warn!("storing the settings failed again: {}", e);
                    StorageError::Flash
                })?;
        }
        info!("settings stored");
        Ok(())
    }

    fn region(&mut self) -> Result<FlashRegion<'_, 'static>, StorageError> {
        let partition = find_partition(&mut self.flash)?;
        Ok(partition.as_flash_region(&mut self.flash))
    }
}

fn find_partition(flash: &mut FlashStorage<'static>) -> Result<PartitionEntry, StorageError> {
    let mut buffer = [0u8; PARTITION_TABLE_MAX_LEN];
    let table = read_partition_table(flash, &mut buffer).map_err(|e| {
        warn!("reading the partition table failed: {}", e);
        StorageError::Flash
    })?;
    table
        .iter()
        .find(|p| p.label_as_str() == PARTITION_LABEL)
        .ok_or(StorageError::NoPartition)
}

type NoCache = Cache<Uncached, Uncached, Uncached, u8>;
type Map<'r, 'a> = MapStorage<u8, BlockingAsync<NorFlashRegion<'r, 'a, 'static>>, NoCache>;

fn open<'r, 'a>(region: &'r mut FlashRegion<'a, 'static>) -> Result<Map<'r, 'a>, StorageError> {
    let size = region.partition_size() as u32;
    let flash = region.as_nor_flash().map_err(|e| {
        warn!("settings partition can't be used: {}", e);
        StorageError::NoPartition
    })?;
    let config = MapConfig::try_new(0..size).map_err(|e| {
        warn!("settings partition can't be used: {}", e);
        StorageError::NoPartition
    })?;
    Ok(MapStorage::new(
        BlockingAsync::new(flash),
        config,
        Cache::new_uncached(),
    ))
}
