//! ParaDOS's disc formats. ParaDOS keeps AMSDOS's directory and file headers, so the files are
//! those of [`cpclib_amsdos`]; only where the directory and the blocs are differs.
//!
//! | first sector | sectors | bloc | blocs | directory entries | extents per entry |
//! |---|---|---|---|---|---|
//! | &91 (400K) | 10 | 2K | 200 | 128 | 2 |
//! | &81 | 10 | 1K | 205 | 64 | 1 |
//!
//! These are the disc parameter blocks ParaDOS 1.2+ sets up, and a file written here on each was
//! loaded by it, its copy saved by ParaDOS read back here. Its other numberings (&51, &71 and
//! &A1, which it did not read back as described by their parameter blocks) and the double-sided
//! ROMDOS formats are not handled.

use cpclib_amsdos::{AmsdosError, AmsdosLayout, AmsdosManagerMut, AmsdosManagerNonMut};
use cpclib_disc::disc::Disc;
use cpclib_disc::edsk::Head;

/// The 400K format: sectors &91 to &9A
pub const PARADOS_400K: AmsdosLayout = AmsdosLayout {
    reserved_tracks: 0,
    first_sector: 0x91,
    sectors_per_track: 10,
    blocs: 200,
    block_sectors: 4,
    directory_entries: 128,
    extent_mask: 1
};

/// Sectors &81 to &8A, blocs of 1K
pub const PARADOS_10_SECTORS: AmsdosLayout = AmsdosLayout {
    reserved_tracks: 0,
    first_sector: 0x81,
    sectors_per_track: 10,
    blocs: 205,
    block_sectors: 2,
    directory_entries: 64,
    extent_mask: 0
};

/// The ParaDOS format whose lowest sector number is `first_sector`
pub fn layout_from_first_sector(first_sector: u8) -> Option<AmsdosLayout> {
    [PARADOS_400K, PARADOS_10_SECTORS]
        .into_iter()
        .find(|layout| layout.first_sector == first_sector)
}

/// The layout of a side of a disc under ParaDOS, which reads AMSDOS's formats too. `None` when
/// track 0 is not formatted.
pub fn layout<D: Disc, S: Into<Head> + Copy>(disc: &D, head: S) -> Option<AmsdosLayout> {
    let first = disc.track_min_sector(head, 0)?;
    Some(layout_from_first_sector(first).unwrap_or_else(|| AmsdosLayout::from_first_sector(first)))
}

fn layout_or_error<D: Disc>(disc: &D, head: Head) -> Result<AmsdosLayout, AmsdosError> {
    layout(disc, head).ok_or_else(|| {
        AmsdosError::Various("Disc has no formatted track 0: no layout".to_string())
    })
}

/// Read the files of a disc, as ParaDOS lays it out
pub fn manager<'d, D: Disc, S: Into<Head>>(
    disc: &'d D,
    head: S
) -> Result<AmsdosManagerNonMut<'d, D>, AmsdosError> {
    let head = head.into();
    let layout = layout_or_error(disc, head)?;
    Ok(AmsdosManagerNonMut::with_layout(disc, head, layout))
}

/// Read and write the files of a disc, as ParaDOS lays it out
pub fn manager_mut<'d, D: Disc, S: Into<Head>>(
    disc: &'d mut D,
    head: S
) -> Result<AmsdosManagerMut<'d, D>, AmsdosError> {
    let head = head.into();
    let layout = layout_or_error(disc, head)?;
    Ok(AmsdosManagerMut::with_layout(disc, head, layout))
}
