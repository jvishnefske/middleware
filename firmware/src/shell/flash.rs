//! Partition-scoped NOR flash over `esp_hal::flash::Flash` and
//! `esp_bootloader_esp_idf`'s safe [`FlashRegion`] view.
//!
//! `PayloadStore`, `TrustStore`, and `BindingStore` address flash by the
//! absolute byte offsets read from the partition table and share one
//! `embedded_storage::nor_flash::NorFlash` handle (`PayloadStore` owns it
//! and lends it back for trust and binding writes). [`PartitionedFlash`]
//! routes each absolute access to the matching [`PartitionEntry`]'s
//! [`FlashRegion`], so no `unsafe` raw flash write/erase is needed and any
//! access outside the configured data partitions is rejected with
//! `OutOfBounds`.

use embedded_storage::nor_flash::{ErrorType, MultiwriteNorFlash, NorFlash, ReadNorFlash};
use esp_bootloader_esp_idf::partitions::{Error, FlashRegion, FlashStorage, PartitionEntry};

/// Maximum number of data partitions routed by [`PartitionedFlash`]
/// (`payload`, `trust`, and `binding`).
pub const MAX_PARTITIONS: usize = 3;

/// Safe `NorFlash` adapter over [`FlashStorage`] restricted to a fixed set
/// of data partitions.
pub struct PartitionedFlash {
    flash: FlashStorage<'static>,
    entries: [Option<PartitionEntry>; MAX_PARTITIONS],
}

impl PartitionedFlash {
    /// Wraps `flash`, allowing reads, writes, and erases only inside
    /// `entries`.
    pub fn new(
        flash: FlashStorage<'static>,
        entries: [Option<PartitionEntry>; MAX_PARTITIONS],
    ) -> Self {
        PartitionedFlash { flash, entries }
    }

    /// Borrows the [`FlashRegion`] covering `[offset, offset + len)` and
    /// returns it with the partition-relative start offset.
    fn region_for(
        &mut self,
        offset: u32,
        len: u32,
    ) -> Result<(FlashRegion<'_, 'static>, u32), Error> {
        let end = offset.checked_add(len).ok_or(Error::OutOfBounds)?;
        let entry = self
            .entries
            .iter()
            .flatten()
            .copied()
            .find(|e| {
                let start = e.offset();
                let limit = start.saturating_add(e.len());
                offset >= start && end <= limit
            })
            .ok_or(Error::OutOfBounds)?;
        let rel = offset - entry.offset();
        let region = entry.as_flash_region(&mut self.flash)?;
        Ok((region, rel))
    }
}

impl ErrorType for PartitionedFlash {
    type Error = Error;
}

impl ReadNorFlash for PartitionedFlash {
    const READ_SIZE: usize = FlashRegion::READ_SIZE;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
        let len = u32::try_from(bytes.len()).map_err(|_| Error::OutOfBounds)?;
        let (mut region, rel) = self.region_for(offset, len)?;
        region.read(rel, bytes)
    }

    fn capacity(&self) -> usize {
        self.flash.capacity()
    }
}

impl NorFlash for PartitionedFlash {
    const WRITE_SIZE: usize = FlashRegion::WRITE_SIZE;
    const ERASE_SIZE: usize = FlashRegion::ERASE_SIZE;

    fn erase(&mut self, from: u32, to: u32) -> Result<(), Self::Error> {
        let len = to.checked_sub(from).ok_or(Error::OutOfBounds)?;
        let (mut region, rel) = self.region_for(from, len)?;
        region.erase(rel, rel + len)
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Self::Error> {
        let len = u32::try_from(bytes.len()).map_err(|_| Error::OutOfBounds)?;
        let (mut region, rel) = self.region_for(offset, len)?;
        region.write(rel, bytes)
    }
}

impl MultiwriteNorFlash for PartitionedFlash {}
