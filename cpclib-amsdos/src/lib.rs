//! AMSDOS's file system on the discs of `cpclib-disc`.

mod disc_ext;
#[cfg(feature = "cmdline")]
pub mod dskmanager;
pub mod hideur;
mod header_io;

pub use disc_ext::AmsdosDisc;
pub use header_io::{read, split_header};

use std::convert::{TryFrom, TryInto};
use std::io::Read;
use std::iter::Iterator;

use arrayref::array_ref;
use cpclib_common::bitfield::Bit;
use cpclib_common::camino::Utf8Path;
use delegate::delegate;
use fs_err::File;
use thiserror::Error;

use cpclib_disc::disc::Disc;
use cpclib_disc::edsk::Head;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum AmsdosError {
    #[error("No more entries available.")]
    NoEntriesAvailable,

    #[error("No more blocs available.")]
    NoBlocAvailable,

    #[error("File larger than 64kb")]
    FileLargerThan64Kb,

    #[error("Invalid header")]
    InvalidHeader,

    #[error("IO error: {0}")]
    IO(String),

    #[error("Various error: {0}")]
    Various(String),

    #[error("File name error: {}", msg)]
    WrongFileName { msg: String },

    #[error("File `{0}` already present in disc")]
    FileAlreadyExists(String),

    #[error("File `{0}` not present in disc")]
    FileDoesNotExist(String)
}

impl From<std::io::Error> for AmsdosError {
    fn from(err: std::io::Error) -> Self {
        AmsdosError::IO(err.to_string())
    }
}

impl From<String> for AmsdosError {
    fn from(err: String) -> Self {
        AmsdosError::Various(err)
    }
}

/// The AmsdosFileName structure is used to encode several informations
/// - the user
/// - the filename (up to 8 chars)
/// - the extension (up to 3 chars)
///   It does not contain property information
#[derive(Clone, Copy)]
pub struct AmsdosFileName {
    user: u8,
    name: [u8; 8],
    extension: [u8; 3]
}

impl std::fmt::Debug for AmsdosFileName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}.{}", self.user(), self.name(), self.extension())
    }
}

impl PartialEq for AmsdosFileName {
    fn eq(&self, other: &Self) -> bool {
        self.user == other.user
            && self.name().to_uppercase() == other.name().to_uppercase()
            && self.extension().to_uppercase() == other.extension().to_uppercase()
    }
}

#[allow(missing_docs)]
impl AmsdosFileName {
    pub fn filename_header_format(&self) -> &[u8; 8] {
        // let mut content = [' ' as u8;8];
        // println!("*{:?}*", self.name);
        // for (i, c) in self.name.as_bytes().iter().enumerate() {
        // content[i] = *c;
        // }
        // content
        &self.name
    }

    pub fn extension_header_format(&self) -> &[u8; 3] {
        // let mut content = [' ' as u8;3];
        // for (i, c) in self.extension.as_bytes().iter().enumerate() {
        // content[i] = *c;
        // }
        // content
        &self.extension
    }

    pub fn from_slice(slice: &[u8]) -> Self {
        Self::from_entry_format(array_ref!(slice, 0, 12))
    }

    /// Create an amsdos filename from a catalog entry buffer
    pub fn from_entry_format(buffer: &[u8; 12]) -> Self {
        let user: u8 = buffer[0];
        let name: [u8; 8] = *array_ref!(buffer, 1, 8);
        // Remove bit 7 of each char
        let mut extension: [u8; 3] = *array_ref!(buffer, 9, 3);
        extension.iter_mut().for_each(|b| *b &= 0b0111_1111);

        Self {
            user,
            name,
            extension
        }
    }

    /// Build a filename compatible with the catalog entry format
    pub fn to_entry_format(&self, system: bool, read_only: bool) -> [u8; 12] {
        let mut buffer = [0; 12];

        buffer[0] = self.user;
        buffer[1..9].copy_from_slice(self.filename_header_format().as_ref());
        buffer[9..].copy_from_slice(self.extension_header_format().as_ref());

        if system {
            buffer[10] += 0b1000_0000;
        }
        if read_only {
            buffer[9] += 0b1000_0000;
        }

        buffer
    }

    pub fn user(&self) -> u8 {
        self.user
    }

    pub fn set_user(&mut self, user: u8) {
        self.user = user;
    }

    pub fn name(&self) -> String {
        String::from_utf8_lossy(&self.name)
            .into_owned()
            .trim()
            .to_owned()
    }

    pub fn extension(&self) -> String {
        String::from_utf8_lossy(&self.extension)
            .into_owned()
            .trim()
            .to_owned()
    }

    /// Produce the filname as expected by AMSDOS including . for empty extension
    pub fn filename(&self) -> String {
        format!("{}.{}", self.name(), self.extension())
    }

    /// Produce the filname as expected by AMSDOS excluding . for empty extension
    pub fn ibm_filename(&self) -> String {
        if self.extension().is_empty() {
            self.name()
        }
        else {
            format!("{}.{}", self.name(), self.extension())
        }
    }

    pub fn filename_with_user(&self) -> String {
        format!("{}:{}.{}", self.user(), self.name(), self.extension())
    }

    pub fn set_filename<S: AsRef<str>>(&mut self, filename: S) {
        let filename = filename.as_ref();
        if let Some(idx) = filename.find('.') {
            self.set_name(&filename[0..idx]);
            self.set_extension(&filename[idx + 1..filename.len()])
        }
        else {
            self.set_name(filename);
            self.set_extension("");
        }
    }

    pub fn set_name<S: AsRef<str>>(&mut self, name: S) {
        let name = name.as_ref().as_bytes();
        for idx in 0..8 {
            self.name[idx] = if idx < name.len() {
                *name.get(idx).unwrap()
            }
            else {
                b' '
            };
        }
    }

    pub fn set_extension<S: AsRef<str>>(&mut self, extension: S) {
        let extension = extension.as_ref().as_bytes();
        for idx in 0..3 {
            self.extension[idx] = if idx < extension.len() {
                *extension.get(idx).unwrap()
            }
            else {
                b' '
            };
        }
    }

    // A filename can only contains the chars a-z A-Z 0-9 ! " # $ & ' +  @ ^ ' } {
    // when typed in the CPC. However, onmy upper case is used in the discs. So lowercase is not allowedthere
    pub fn is_valid(&self) -> bool {
        self.name().bytes().all(Self::is_valid_char)
            && self.extension().bytes().all(Self::is_valid_char)
        // && self.user() <= 16 // some demos user 128
    }

    pub fn is_strictly_valid(&self) -> bool {
        self.is_valid() && self.user() <= 16
    }

    pub fn is_valid_char(char: u8) -> bool {
        // (char >= 'a' as u8 && char <= 'z' as u8) ||
        // by definition ' ' is already used to fill space

        char.is_ascii_uppercase()
            || char.is_ascii_digit()
            || char == b'!'
            || char == b'"'
            || char == b'#'
            || char == b'$'
            || char == b'&'
            || char == b'+'
            || char == b'@'
            || char == b'^'
            || char == b'\''
            || char == b'{'
            || char == b'}'
            || char == b'-'
            || char == b' '
    }

    // Build a AmsdosFileName ensuring the case is correct
    pub fn new_correct_case<S1, S2>(
        user: u8,
        filename: S1,
        extension: S2
    ) -> Result<Self, AmsdosError>
    where
        S1: AsRef<str>,
        S2: AsRef<str>
    {
        Self::new_incorrect_case(
            user,
            &filename.as_ref().to_ascii_uppercase(),
            &extension.as_ref().to_ascii_uppercase()
        )
    }

    // Build a AmsdosFileName without checking case
    pub fn new_incorrect_case(
        user: u8,
        filename: &str,
        extension: &str
    ) -> Result<Self, AmsdosError> {
        let filename = filename.trim();
        let extension = extension.trim();

        // TODO check the user validity
        if filename.len() > 8 {
            return Err(AmsdosError::WrongFileName {
                msg: format!("{filename} should use at most 8 chars")
            });
        }

        if extension.len() > 3 {
            return Err(AmsdosError::WrongFileName {
                msg: format!("{extension} should use at most 3 chars")
            });
        }

        if !filename.eq_ignore_ascii_case(filename) {
            return Err(AmsdosError::WrongFileName {
                msg: format!("{filename} contains non ascii characters")
            });
        }

        if !extension.eq_ignore_ascii_case(extension) {
            return Err(AmsdosError::WrongFileName {
                msg: format!("{extension} contains non ascii characters")
            });
        }

        let name = {
            let mut encoded_filename = [b' '; 8];
            for (idx, c) in filename.as_bytes().iter().enumerate() {
                encoded_filename[idx] = *c
            }
            encoded_filename
        };

        let extension = {
            let mut encoded_extension = [b' '; 3];
            for (idx, c) in extension.as_bytes().iter().enumerate() {
                encoded_extension[idx] = *c
            }
            encoded_extension
        };

        // TODO see if upercase is needed
        let fname = Self {
            user,
            name,
            extension
        };

        // we do not call fname.is_valid because it will reject it due to low<er case fname
        Ok(fname)
    }
}

impl TryFrom<&String> for AmsdosFileName {
    type Error = AmsdosError;

    fn try_from(value: &String) -> Result<Self, Self::Error> {
        let value = value.as_str();
        value.try_into()
    }
}
// TODO use tryfrom asap
impl TryFrom<&str> for AmsdosFileName {
    type Error = AmsdosError;

    /// Make a filename conversion by considering the following format is used: user:name.extension
    fn try_from(content: &str) -> Result<Self, Self::Error> {
        let (user, rest) = match content.find(':') {
            None => (0, content),
            Some(pos) => {
                (
                    content[..pos].parse::<u8>().map_err(|e| {
                        AmsdosError::WrongFileName {
                            msg: format!("Error when decoding user value {e}.")
                        }
                    })?,
                    &content[(pos + 1)..]
                )
            },
        };

        let (filename, extension) = match rest.find('.') {
            None => (rest, ""),
            Some(idx) => (&rest[..idx], &rest[(idx + 1)..])
        };

        Self::new_correct_case(user, filename, extension)
    }
}

#[derive(Clone, Copy, PartialEq)]
/// Encodes the amsdos file type
pub enum AmsdosFileType {
    /// Basic file type
    Basic = 0,
    /// Protected binary file type
    Protected = 1,
    /// Binary file type
    Binary = 2
}

impl TryFrom<u8> for AmsdosFileType {
    type Error = AmsdosError;

    fn try_from(val: u8) -> Result<Self, Self::Error> {
        match val {
            0 => Ok(AmsdosFileType::Basic),
            1 => Ok(AmsdosFileType::Protected),
            2 => Ok(AmsdosFileType::Binary),
            _ => {
                Err(AmsdosError::Various(format!(
                    "{val} is not a valid file type"
                )))
            },
        }
    }
}

impl std::fmt::Debug for AmsdosFileType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let repr = match self {
            AmsdosFileType::Basic => "Basic",
            AmsdosFileType::Protected => "Protected",
            AmsdosFileType::Binary => "Binary"
        };
        write!(f, "{repr}")
    }
}
/// Encode the index of a bloc
#[derive(Debug, Copy, Clone, Eq, Ord, PartialEq, PartialOrd, Default)]
pub enum BlocIdx {
    /// The block is not used
    #[default]
    Empty,
    /// The block is deleted
    Deleted, // TODO find a real name
    /// Index of a real bloc
    Index(std::num::NonZeroU8)
}

impl From<u8> for BlocIdx {
    fn from(val: u8) -> Self {
        match val {
            0 => BlocIdx::Empty,
            0xE5 => BlocIdx::Deleted,
            val => BlocIdx::Index(unsafe { std::num::NonZeroU8::new_unchecked(val) })
        }
    }
}

impl From<&BlocIdx> for u8 {
    fn from(b: &BlocIdx) -> u8 {
        match b {
            BlocIdx::Empty => 0,
            BlocIdx::Deleted => 0xE5,
            BlocIdx::Index(val) => val.get()
        }
    }
}

#[allow(missing_docs)]
impl BlocIdx {
    pub fn is_valid(self) -> bool {
        matches!(self, BlocIdx::Index(_))
    }

    pub fn value(self) -> u8 {
        (&self).into()
    }

    /// only valid for a valid block
    #[allow(clippy::cast_possible_truncation)]
    pub fn track(self) -> u8 {
        ((u16::from(self.value()) << 1) / 9) as u8
    }

    /// only valid for a valid block
    #[allow(clippy::cast_possible_truncation)]
    pub fn sector(self) -> u8 {
        ((u16::from(self.value()) << 1) % 9) as u8
    }
}

// http://www.cpc-power.com/cpcarchives/index.php?page=articles&num=92
#[derive(Debug, Clone, Copy, PartialEq)]
/// Represents an entry in the Amsdos Catalog
pub struct AmsdosEntry {
    /// Location of the entry in the catalog
    pub(crate) idx: u8,
    /// Name of the file
    pub(crate) file_name: AmsdosFileName,
    pub(crate) read_only: bool,
    pub(crate) system: bool,
    pub(crate) num_page: u8,
    /// Encoded page size
    pub(crate) page_size: u8,
    /// list of block indexes
    pub(crate) blocs: [BlocIdx; 16]
}

impl std::fmt::Display for AmsdosEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let fname = self.amsdos_filename().filename_with_user();
        let size = self.used_space();

        write!(f, "{fname} {size}K")
    }
}

#[allow(missing_docs)]
impl AmsdosEntry {
    delegate! {
        to self.file_name {
            pub fn user(&self) -> u8;
            pub fn set_user(&mut self, user: u8);

            pub fn name(&self) -> String;
            pub fn extension(&self) -> String;
            pub fn filename(&self) -> String;
            pub fn filename_with_user(&self) -> String;

            pub fn set_filename<S:AsRef<str>>(&mut self, filename: S);
            pub fn set_name<S:AsRef<str>>(&mut self, name: S);
            pub fn set_extension<S:AsRef<str>>(&mut self, extension: S);
        }
    }

    /// Provide the size, in Kb, eaten by the file on disc
    pub fn used_space(&self) -> usize {
        (self.nb_blocs() * DATA_SECTOR_SIZE * 2) / 1024
    }

    /// Check if the given filename corresponds to the entry
    pub fn belongs_to(&self, filename: &AmsdosFileName) -> bool {
        &self.file_name == filename
    }

    pub fn amsdos_filename(&self) -> &AmsdosFileName {
        &self.file_name
    }

    pub fn from_slice(idx: u8, slice: &[u8]) -> Self {
        Self::from_buffer(idx, array_ref!(slice, 0, 32))
    }

    /// Create the entry from its 32 bytes
    pub fn from_buffer(idx: u8, buffer: &[u8; 32]) -> Self {
        Self {
            idx,
            file_name: AmsdosFileName::from_entry_format(array_ref!(buffer, 0, 12)),
            read_only: Bit::bit(&buffer[1 + 8], 7),
            system: Bit::bit(&buffer[1 + 8 + 1], 7),
            num_page: buffer[12],
            page_size: buffer[15],
            blocs: {
                let blocs = buffer[16..]
                    .iter()
                    .map(|&b| BlocIdx::from(b))
                    .collect::<Vec<BlocIdx>>();
                let mut array_blocs = [BlocIdx::default(); 16];
                array_blocs[..16].clone_from_slice(&blocs[..16]);
                array_blocs
            }
        }
    }

    /// Returns the list of used blocs by tis entry
    pub fn used_blocs(&self) -> &[BlocIdx] {
        &self.blocs[..(self.nb_blocs().min(16))]
    }

    /// The 128 bytes records of the entry, on a disc of this `layout`
    pub fn records(&self, layout: &AmsdosLayout) -> usize {
        usize::from(self.num_page & layout.extent_mask) * 128
            + usize::from(self.page_size.min(0x80))
    }

    /// The blocs of the entry, on a disc of this `layout` ([`Self::used_blocs`] is AMSDOS's)
    pub fn blocs_in(&self, layout: &AmsdosLayout) -> &[BlocIdx] {
        let per_bloc = layout.block_size() / 128;
        &self.blocs[..self.records(layout).div_ceil(per_bloc).min(16)]
    }

    /// Compute the real number of blocs to read
    pub fn nb_blocs(&self) -> usize {
        (self.page_size as usize + 7) >> 3
    }

    /// Set the number of blocs
    pub fn set_blocs(&mut self, blocs: &[BlocIdx]) {
        let mut nb_blocs = 0;
        for idx in 0..16 {
            self.blocs[idx] = if blocs.len() > idx {
                nb_blocs += 1;
                blocs[idx]
            }
            else {
                BlocIdx::Empty
            }
        }

        self.page_size = (nb_blocs << 3) - 7;
    }

    pub fn as_bytes(&self) -> [u8; 32] {
        let mut bytes = [0; 32];
        bytes[0..12].copy_from_slice(
            self.file_name
                .to_entry_format(self.system, self.read_only)
                .as_ref()
        );
        bytes[12] = self.num_page;
        bytes[15] = self.page_size;
        bytes[16..].copy_from_slice(
            &self
                .blocs
                .iter()
                .map(|b| -> u8 { b.into() })
                .collect::<Vec<u8>>()
        );

        bytes
    }

    pub fn len() -> usize {
        32
    }

    pub fn is_erased(&self) -> bool {
        self.file_name.user() == 0xE5
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn is_system(&self) -> bool {
        self.system
    }

    pub fn set_system(&mut self) {
        self.system = true;
    }

    pub fn set_read_only(&mut self) {
        self.read_only = true;
    }

    pub fn unset_system(&mut self) {
        self.system = false;
    }

    pub fn unset_read_only(&mut self) {
        self.read_only = false;
    }

    pub fn set_num_page(&mut self, num: u8) {
        self.num_page = num;
    }

    pub fn page_size(&self) -> u8 {
        self.page_size
    }

    pub fn set_page_size(&mut self, size: u8) {
        self.page_size = size;
    }

    pub fn format(&self) -> String {
        format!(
            "{}:{}.{}",
            self.file_name.user,
            self.file_name.name(),
            self.file_name.extension()
        )
    }
}

/// Encode the catalog of an existing disc
#[derive(PartialEq)]
pub struct AmsdosEntries {
    /// List of entried in the catalog
    entries: Vec<AmsdosEntry>,
    /// The kilobytes of a bloc of the disc they come from
    block_kilobytes: usize
}

impl std::fmt::Debug for AmsdosEntries {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for entry in self.used_entries() {
            write!(f, "{entry:?}")?;
        }
        Ok(())
    }
}

/// Encode a file in the catalog. This file can be represented by several entries
#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub struct AmsdosCatalogEntry {
    track: u8,
    sector: u8,
    file_name: AmsdosFileName,
    read_only: bool,
    system: bool,
    /// The indices, in the real catalog, of the entries that represent this one
    entries_idx: Vec<u8>,
    blocs: Vec<BlocIdx>,
    block_kilobytes: usize
}

impl AmsdosCatalogEntry {
    /// Return the file name component of the entry
    pub fn file_name(&self) -> &AmsdosFileName {
        &self.file_name
    }
}

impl From<(u8, u8, AmsdosEntry)> for AmsdosCatalogEntry {
    fn from(e: (u8, u8, AmsdosEntry)) -> Self {
        let (track, sector, e) = e;
        Self {
            track,
            sector,
            file_name: e.file_name,
            read_only: e.read_only,
            system: e.system,
            entries_idx: vec![e.idx],
            block_kilobytes: 1,
            blocs: e
                .blocs
                .iter()
                .filter_map(|b| if b.is_valid() { Some(*b) } else { None })
                .collect()
        }
    }
}

#[allow(missing_docs)]
impl AmsdosCatalogEntry {
    fn merge_entries(e1: &Self, e2: &Self) -> Self {
        assert_eq!(e1.file_name, e2.file_name);

        Self {
            track: e1.track.min(e2.track),
            sector: e1.sector.min(e2.sector),
            file_name: e1.file_name,
            read_only: e1.read_only,
            system: e1.system,
            block_kilobytes: e1.block_kilobytes,
            entries_idx: {
                let mut idx = e1.entries_idx.clone();
                idx.extend_from_slice(&e2.entries_idx);
                idx
            },
            blocs: {
                let mut blocs = e1.blocs.clone();
                blocs.extend_from_slice(&e2.blocs);
                blocs
            }
        }
    }

    pub fn read_only(&self) -> bool {
        self.read_only
    }

    pub fn system(&self) -> bool {
        self.system
    }

    pub fn blocs(&self) -> &[BlocIdx] {
        &self.blocs
    }

    /// Size in kilobytes
    pub fn size(&self) -> usize {
        self.blocs.len() * self.block_kilobytes
    }

    /// The indices, in the directory, of the entries of the file
    pub fn entries_idx(&self) -> &[u8] {
        &self.entries_idx
    }
}

/// The AmsdosCatalog represents the catalog of a disc. It contains only valid entries and merge common ones
#[derive(Debug, Clone)]
#[allow(missing_docs)]
pub struct AmsdosCatalog {
    entries: Vec<AmsdosCatalogEntry>
}

#[allow(missing_docs)]
impl From<&AmsdosEntries> for AmsdosCatalog {
    fn from(entries: &AmsdosEntries) -> Self {
        let mut novel: Vec<AmsdosCatalogEntry> = Vec::new();

        for current_entry in entries.without_erased_entries().map(|e| {
            AmsdosCatalogEntry::from((entries.track(e).unwrap(), entries.sector(e).unwrap(), *e))
        }) {
            let mut added = false;
            for entry in &mut novel {
                if entry.file_name == current_entry.file_name {
                    *entry = AmsdosCatalogEntry::merge_entries(entry, &current_entry);
                    added = true;
                    break;
                }
            }

            if !added {
                novel.push(current_entry.clone())
            }
        }

        for entry in &mut novel {
            entry.block_kilobytes = entries.block_kilobytes;
        }

        Self { entries: novel }
    }
}

impl std::ops::Index<usize> for AmsdosCatalog {
    type Output = AmsdosCatalogEntry;

    fn index(&self, idx: usize) -> &Self::Output {
        &self.entries[idx]
    }
}
#[allow(missing_docs)]
impl AmsdosCatalog {
    /// Returns the number of entries in the catalog
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Check if the catalog is empty
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The files of the catalog
    pub fn iter(&self) -> impl Iterator<Item = &AmsdosCatalogEntry> {
        self.entries.iter()
    }

    /// Create an alphabetically sorted version of the catalog
    pub fn sorted_alphabetically(&self) -> Self {
        let mut copy: Self = self.clone();
        copy.entries
            .sort_by_key(|entry| entry.file_name().to_entry_format(false, false));
        copy
    }

    /// Create a physically sorted version of the catalog
    pub fn sorted_physically(&self) -> Self {
        let mut copy: Self = self.clone();
        copy.entries
            .sort_by_key(|entry| (entry.track, entry.sector));
        copy
    }

    /// Create a physically and alphabetically sorted version of the catalog
    pub fn sorted_physically_and_alphabetically(&self) -> Self {
        let mut copy: Self = self.clone();
        copy.entries.sort_by_key(|entry| {
            (
                entry.track,
                entry.sector,
                entry.file_name().to_entry_format(false, false)
            )
        });
        copy
    }
}

#[allow(missing_docs)]
impl AmsdosEntries {
    /// Generate a catalog that is more user friendly
    pub fn to_amsdos_catalog(&self) -> AmsdosCatalog {
        AmsdosCatalog::from(self)
    }

    /// Return the index of the entry
    pub fn entry_index(&self, entry: &AmsdosEntry) -> Option<usize> {
        (0..self.entries.len()).find(|&idx| &self.entries[idx] == entry)
    }

    /// Return the track that contains the entry, on a DATA disc (the directory is on the first
    /// track after the reserved ones on the others)
    pub fn track(&self, entry: &AmsdosEntry) -> Option<u8> {
        self.entry_index(entry).map(|_| 0)
    }

    /// Return the sector that contains the entry, on a DATA disc (16 entries per sector)
    pub fn sector(&self, entry: &AmsdosEntry) -> Option<u8> {
        self.entry_index(entry)
            .map(|idx| DATA_FIRST_SECTOR_NUMBER + (idx / 16) as u8)
    }

    pub fn get_entry_mut(&mut self, idx: usize) -> &mut AmsdosEntry {
        &mut self.entries[idx]
    }

    /// Generate a binary version that can be used to export the catalog (its first 64 entries)
    pub fn as_bytes(&self) -> [u8; 64 * 32] {
        let mut content = [0; 64 * 32];
        for i in 0..64 {
            content[i * 32..(i + 1) * 32].copy_from_slice(&self.entries[i].as_bytes());
        }
        content
    }

    /// Manually create the catalog from a byte slice. Usefull to manipulate catarts
    pub fn from_slice(slice: &[u8]) -> Self {
        let mut entries = Vec::new();
        for i in 0..64 {
            entries.push(AmsdosEntry::from_slice(
                i as _,
                &slice[i * 32..(i + 1) * 32]
            ))
        }
        Self {
            entries,
            block_kilobytes: 1
        }
    }

    /// Returns all the entries of the catalog
    pub fn all_entries(&self) -> impl Iterator<Item = &AmsdosEntry> {
        self.entries.iter()
    }

    /// Returns an iterator on the visible entries : they are not erased and are not system entries
    pub fn visible_entries(&self) -> impl Iterator<Item = &AmsdosEntry> {
        self.entries
            .iter()
            .filter(|&entry| !entry.is_erased() && !entry.is_system())
    }

    /// Returns an iterator on the entries not erased
    pub fn without_erased_entries(&self) -> impl Iterator<Item = &AmsdosEntry> {
        self.entries.iter().filter(|&entry| !entry.is_erased())
    }

    pub fn used_entries(&self) -> impl Iterator<Item = &AmsdosEntry> {
        self.entries
            .iter()
            .filter(|&entry| entry.page_size > 0 && !entry.is_erased())
    }

    /// Returns entries erased
    pub fn free_entries(&self) -> impl Iterator<Item = &AmsdosEntry> {
        self.entries
            .iter()
            .filter(|&entry| entry.is_erased() || entry.page_size == 0)
    }

    /// Return all the entries that correspond to a given file
    pub fn for_file(
        &self,
        filename: &AmsdosFileName
    ) -> impl Iterator<Item = &AmsdosEntry> + use<'_> {
        let filename: AmsdosFileName = *filename;
        self.entries
            .iter()
            .filter(move |&entry| entry.page_size > 0 && entry.belongs_to(&filename))
    }

    /// Returns one available entry or None if there is no entry
    pub fn one_empty_entry(&self) -> Option<&AmsdosEntry> {
        self.free_entries().next()
    }

    /// Returns the blocs that are not referenced in the catalog.
    /// Bloc used in erased files are returned (so they may be broken)
    pub fn available_blocs(&self) -> impl Iterator<Item = BlocIdx> + use<> {
        // first 2 blocs are not available if we trust idsk. So  I do the same

        let used_blocs = self
            .used_entries()
            .flat_map(|e| e.blocs.iter())
            .copied()
            .collect::<std::collections::BTreeSet<BlocIdx>>();

        (2..=255)
            .map(BlocIdx::from)
            .filter(|&v| v.is_valid()) // TODO I'm pretty sure there is womething wrong there with the erased value
            .filter(move |b| !used_blocs.contains(b))
    }

    /// Returns one available bloc or None if there is no entry
    pub fn one_empty_bloc(&self) -> Option<BlocIdx> {
        self.available_blocs().next()
    }
}

#[allow(unused)]
const DIRECTORY_SIZE: usize = 64;
#[allow(unused)]
const DATA_SECTORS: [u8; 9] = [0xC1, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9];
#[allow(unused)]
const SYSTEM_SECTORS: [u8; 9] = [0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49];
#[allow(unused)]
const DATA_NB_RECORDS_PER_TRACK: u8 = 36;
#[allow(unused)]
const DATA_BLOCK_SHIFT: u8 = 3;
#[allow(unused)]
const DATA_BLOCK_MASK: u8 = 7;
#[allow(unused)]
const DATA_EXTENT_MASK: u8 = 0;
#[allow(unused)]
const DATA_NB_BLOCKS: u8 = 180;
#[allow(unused)]
const DATA_TWO_DIRECTORY_BLOCKS: u8 = 0x00C0;
#[allow(unused)]
const DATA_SIZE_OF_CHECKSUM_VECTOR: u8 = 16;
#[allow(unused)]
const DATA_RESERVED_TRACK: u8 = 0;
#[allow(unused)]
const DATA_FIRST_SECTOR_NUMBER: u8 = DATA_SECTORS[0];
#[allow(unused)]
const SYSTEM_FIRST_SECTOR_NUMBER: u8 = SYSTEM_SECTORS[0];
#[allow(unused)]
const DATA_SECTORS_PER_TRACK: u8 = 9;
#[allow(unused)]
const DATA_GAP_LENGTH_READ_WRITE: u8 = 42;
#[allow(unused)]
const DATA_GAP_LENGTH_FORMAT: u8 = 82;
#[allow(unused)]
const DATA_FILLER_BYTE: u8 = 0xE9;
#[allow(unused)]
const DATA_LOG2_SECTOR_SIZE_MINUS_SEVEN: u8 = 2;
#[allow(unused)]
const DATA_RECORDS_PER_TRACK: u8 = 4;
#[allow(unused)]
const DATA_SECTOR_SIZE: usize = 512;

/// Where the directory and the blocs of a disc are. [`AmsdosLayout::of`] tells AMSDOS's formats
/// by the lowest sector number of track 0:
///
/// | first | format | sectors | bloc | blocs | directory entries | reserved tracks |
/// |---|---|---|---|---|---|---|
/// | &C1 | DATA | 9 | 1K | 180 | 64 | 0 |
/// | &41 | SYSTEM | 9 | 1K | 171 | 64 | 2 |
/// | &01 | IBM | 8 | 1K | 156 | 64 | 1 |
///
/// Any other number is taken for DATA's. Other DOSes give the managers their own layout
/// ([`AmsdosManagerNonMut::with_layout`]), as `cpclib-parados` does. Bloc numbers are 8 bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AmsdosLayout {
    /// The tracks before the directory
    pub reserved_tracks: u8,
    /// The number of the first sector of a track
    pub first_sector: u8,
    pub sectors_per_track: u8,
    /// The blocs of the format (the directory's included)
    pub blocs: usize,
    /// The 512 bytes sectors of a bloc
    pub block_sectors: u8,
    pub directory_entries: usize,
    /// How many 16K extents an entry covers, minus one (the EXM of CP/M)
    pub extent_mask: u8
}

impl AmsdosLayout {
    /// The DATA format
    pub const DATA: Self = Self {
        reserved_tracks: 0,
        first_sector: 0xC1,
        sectors_per_track: 9,
        blocs: DATA_NB_BLOCKS as usize,
        block_sectors: 2,
        directory_entries: DIRECTORY_SIZE,
        extent_mask: 0
    };

    /// The layout of a side of a disc, `None` when its track 0 is not formatted
    pub fn of<D: Disc, S: Into<Head>>(disc: &D, head: S) -> Option<Self> {
        Some(Self::from_first_sector(disc.track_min_sector(head, 0)?))
    }

    /// The layout of the discs whose lowest sector number is `first_sector`
    pub fn from_first_sector(first_sector: u8) -> Self {
        let data = Self {
            first_sector,
            ..Self::DATA
        };
        match first_sector {
            0x41 => {
                Self {
                    reserved_tracks: 2,
                    blocs: 171,
                    ..data
                }
            },
            0x01 => {
                Self {
                    reserved_tracks: 1,
                    sectors_per_track: 8,
                    blocs: 156,
                    ..data
                }
            },
            _ => data
        }
    }

    /// The bytes of a bloc
    pub fn block_size(&self) -> usize {
        usize::from(self.block_sectors) * DATA_SECTOR_SIZE
    }

    /// The 128 bytes records an entry may hold
    pub fn records_per_entry(&self) -> usize {
        128 * (usize::from(self.extent_mask) + 1)
    }

    /// The track and sector number of the 512-byte sector `n` after the reserved tracks
    pub fn place(&self, n: usize) -> (u8, u8) {
        let per_track = usize::from(self.sectors_per_track);
        (
            self.reserved_tracks + (n / per_track) as u8,
            self.first_sector + (n % per_track) as u8
        )
    }

    /// The blocs of the disc: those of the format, fewer on a disc of fewer tracks
    pub fn nb_blocs<D: Disc>(&self, disc: &D) -> usize {
        let tracks = usize::from(disc.nb_tracks_per_head().saturating_sub(self.reserved_tracks));
        self.blocs
            .min(tracks * usize::from(self.sectors_per_track) / usize::from(self.block_sectors))
            .min(256)
    }
}

/// Where the sectors of a bloc are: track and sector number
type BlocAccessInformation = Vec<(u8, u8)>;

/// http://cpctech.cpc-live.com/docs/manual/s968se09.pdf
/// Current implementatin only focus on DATA format
#[allow(missing_docs)]
#[derive(Debug)]
pub struct AmsdosManagerMut<'dsk, D: Disc> {
    disc: &'dsk mut D,
    /// `None`: the one of the disc's AMSDOS format
    layout: Option<AmsdosLayout>,
    head: Head
}

#[derive(Clone, Copy, Debug)]
pub enum AmsdosAddBehavior {
    // Raise an error
    FailIfPresent,
    // Only remove from the table
    ReplaceIfPresent,
    // Remove from the table AND of the sectors
    ReplaceAndEraseIfPresent,
    // Rename with .BAK
    BackupIfPresent
}

impl<'dsk, D: Disc> AmsdosManagerMut<'dsk, D> {
    pub fn new_from_disc<S: Into<Head>>(disc: &'dsk mut D, head: S) -> Self {
        Self {
            disc,
            layout: None,
            head: head.into()
        }
    }

    /// A manager of a disc laid out as `layout` says, whatever its sector numbers
    pub fn with_layout<S: Into<Head>>(disc: &'dsk mut D, head: S, layout: AmsdosLayout) -> Self {
        Self {
            layout: Some(layout),
            ..Self::new_from_disc(disc, head)
        }
    }

    pub fn dsk_mut(&mut self) -> &mut D {
        self.disc
    }

    fn erase_entry(&mut self, entry: &AmsdosEntry) {
        let (track, sector_id) = self.track_and_sector(entry);

        let mut sector = self
            .disc
            .sector_read_bytes(self.head, track, sector_id)
            .unwrap();
        // 16 entries of 32 bytes per sector (in usize: as a u8, the offset of the entries 8 to 15 wraps to those of 0 to 7)
        let idx_in_sector = (usize::from(entry.idx) & 15) << 5;
        let bytes = &mut (sector[idx_in_sector..(idx_in_sector + AmsdosEntry::len())]);
        bytes.fill(0xE5);
        self.disc
            .sector_write_bytes(self.head, track, sector_id, &sector)
            .unwrap();
    }

    /// Write the entry information on disc AFTER the sectors has been set up.
    /// Panic if dsk is invalid
    /// Still stolen to iDSK
    pub fn update_entry(&mut self, entry: &AmsdosEntry) {
        // TODO refactor
        // compute the track/sector
        let (track, sector_id) = self.track_and_sector(entry);

        // eprintln!("head:{:?} track: {} sector: {}", &self.head, track, sector_id);
        let mut sector = self
            .disc
            .sector_read_bytes(self.head, track, sector_id)
            .unwrap();
        // 16 entries of 32 bytes per sector (in usize: as a u8, the offset of the entries 8 to 15 wraps to those of 0 to 7)
        let idx_in_sector = (usize::from(entry.idx) & 15) << 5;
        let bytes = &mut (sector[idx_in_sector..(idx_in_sector + AmsdosEntry::len())]);
        bytes.copy_from_slice(entry.as_bytes().as_ref());
        self.disc
            .sector_write_bytes(self.head, track, sector_id, &sector)
            .unwrap();
    }

    /// Rewrite the whole catalog
    pub fn set_catalog(&mut self, entries: &AmsdosEntries) {
        assert_eq!(64, entries.entries.len());
        for entry in &entries.entries {
            self.update_entry(entry);
        }
    }

    /// Add the given amsdos file to the disc
    /// Code is greatly inspired by idsk with no special verifications.
    /// In case of error, the disk is in a broken state => part of the file may be stored...
    pub fn add_file(
        &mut self,
        file: &AmsdosFile,
        ascii_file_name: Option<&AmsdosFileName>,
        is_system: bool,
        is_read_only: bool,
        behavior: AmsdosAddBehavior
    ) -> Result<(), AmsdosError> {
        // get the filename from the header or separatly for an ascii file
        let filename = if let Some(fname) = ascii_file_name {
            *fname
        }
        else {
            file.amsdos_filename().unwrap()?
        };

        // handle the case where a file is already present
        if let Some(_file) = self.get_file(filename)? {
            match behavior {
                AmsdosAddBehavior::FailIfPresent => {
                    return Err(AmsdosError::FileAlreadyExists(format!("{filename:?}")));
                },
                AmsdosAddBehavior::ReplaceIfPresent => {
                    self.erase_file(filename, false)?;
                },
                AmsdosAddBehavior::BackupIfPresent => {
                    let mut backup_fname = filename;
                    backup_fname.set_extension("BAK");

                    if self.entries_for(backup_fname)?.is_some() {
                        self.erase_file(backup_fname, true)?;
                    }
                    assert!(self.get_file(backup_fname)?.is_none());
                    self.rename(filename, backup_fname)?;
                    assert!(self.get_file(filename)?.is_none());
                    assert!(self.get_file(backup_fname)?.is_some());
                },
                AmsdosAddBehavior::ReplaceAndEraseIfPresent => {
                    self.erase_file(filename, true)?;
                }
            }
        }

        // we know there is no file of the same name and can safely add it
        let content = file.header_and_content();

        let mut file_pos = 0;
        let file_size = content.len();
        let mut nb_entries: usize = 0;
        let layout = {
            let nonmut: AmsdosManagerNonMut<'_, D> = (&*self).into();
            nonmut.layout()?
        };
        let block_size = layout.block_size();

        let mut available_blocs = {
            let nonmut: AmsdosManagerNonMut<'_, D> = (&*self).into();
            nonmut.free_blocs()?.into_iter()
        };

        // println!("File size {} bytes", file_size);
        while file_pos < file_size {
            //     println!("File pos {}", file_pos);
            let entry_idx = match self.catalog()?.one_empty_entry() {
                Some(entry) => entry.idx,
                None => return Err(AmsdosError::NoEntriesAvailable)
            };

            // eprintln!("Will use entry  {entry_idx}");
            //      println!("Select entry {}", entry_idx);
            let records = (file_size - file_pos)
                .div_ceil(128)
                .min(layout.records_per_entry());
            // an entry is numbered by the last of the 16K extents it holds, and counts the
            // records of that one
            let last_extent = records.saturating_sub(1) / 128;
            let entry_num_page = nb_entries * (usize::from(layout.extent_mask) + 1) + last_extent;
            let page_size = records - last_extent * 128;
            nb_entries += 1;

            let nb_blocs = records.div_ceil(block_size / 128);
            let chosen_blocs = {
                let mut chosen_blocs = [BlocIdx::default(); 16];
                for current_chosen_bloc in chosen_blocs.iter_mut().take(nb_blocs) {
                    let bloc_idx = match available_blocs.next() {
                        Some(bloc_idx) => bloc_idx,
                        None => return Err(AmsdosError::NoBlocAvailable)
                    };
                    assert!(bloc_idx.is_valid());
                    *current_chosen_bloc = bloc_idx;
                    // eprintln!("Will use bloc {:?}", bloc_idx);
                    //          println!("Select bloc{:?}", bloc_idx);
                    self.update_bloc(
                        bloc_idx,
                        &AmsdosManagerNonMut::<'dsk, D>::padding(
                            &content[file_pos..(file_pos + block_size).min(file_size)],
                            block_size
                        )
                    )?;
                    // eprintln!("Has updated  bloc {:?}", bloc_idx);

                    file_pos += block_size;
                }
                chosen_blocs
            };

            // Update the entry on disc
            let new_entry = AmsdosEntry {
                idx: entry_idx,
                file_name: filename,
                read_only: is_read_only,
                system: is_system,
                num_page: entry_num_page as u8,
                page_size: page_size as u8,
                blocs: chosen_blocs
            };
            self.update_entry(&new_entry)
        }
        Ok(())
    }

    /// Write bloc content on disc. One bloc use 2 sectors
    /// Implementation is stolen to iDSK
    pub fn update_bloc(&mut self, bloc_idx: BlocIdx, content: &[u8]) -> Result<(), String> {
        let block_size = self.layout_size()?;
        assert_eq!(content.len(), block_size);

        let sectors = self
            .bloc_access_information(bloc_idx)
            .map_err(|e| e.to_string())?;

        for ((track, sector_id), bytes) in sectors.into_iter().zip(content.chunks(DATA_SECTOR_SIZE))
        {
            self.disc
                .sector_write_bytes(self.head, track, sector_id, bytes)?;
        }
        Ok(())
    }

    fn current_layout(&self) -> Option<AmsdosLayout> {
        self.layout
            .or_else(|| AmsdosLayout::of(self.disc, self.head))
    }

    fn layout_size(&self) -> Result<usize, String> {
        self.current_layout()
            .map(|layout| layout.block_size())
            .ok_or_else(|| "Disc has no formatted track 0: no AMSDOS layout".to_string())
    }

    /// Where the directory sector holding `entry` is
    fn track_and_sector(&self, entry: &AmsdosEntry) -> (u8, u8) {
        // the callers (erase_entry, update_entry) panic on an invalid disc
        let layout = self
            .current_layout()
            .expect("disc has no formatted track 0");
        layout.place(usize::from(entry.idx >> 4))
    }

    fn erase_bloc(&mut self, bloc_idx: BlocIdx) -> Result<(), String> {
        let content = vec![0xE5; self.layout_size()?];
        self.update_bloc(bloc_idx, &content)
    }

    pub fn erase_file(
        &mut self,
        filename: AmsdosFileName,
        clear_sectors: bool
    ) -> Result<(), AmsdosError> {
        let entries = self
            .entries_for(filename)?
            .ok_or_else(|| AmsdosError::FileDoesNotExist(format!("{filename:?}")))?;

        if clear_sectors {
            let layout = {
                let nonmut: AmsdosManagerNonMut<'_, D> = (&*self).into();
                nonmut.layout()?
            };
            for b in entries.iter().flat_map(|e| e.blocs_in(&layout)) {
                self.erase_bloc(*b).map_err(AmsdosError::from)?;
            }
        }

        entries.iter().for_each(|e| {
            self.erase_entry(e);
        });

        Ok(())
    }

    /// Set the read-only and system attributes of a file (all its entries)
    pub fn set_attributes(
        &mut self,
        filename: AmsdosFileName,
        read_only: bool,
        system: bool
    ) -> Result<(), AmsdosError> {
        let entries = self
            .entries_for(filename)?
            .ok_or_else(|| AmsdosError::FileDoesNotExist(format!("{filename:?}")))?;
        for mut entry in entries {
            entry.read_only = read_only;
            entry.system = system;
            self.update_entry(&entry);
        }
        Ok(())
    }

    /// Write `header` over the AMSDOS header of a file (its first 128 bytes). The checksum is
    /// computed again.
    pub fn update_header(
        &mut self,
        filename: AmsdosFileName,
        header: &AmsdosHeader
    ) -> Result<(), AmsdosError> {
        let entries = self
            .entries_for(filename)?
            .ok_or_else(|| AmsdosError::FileDoesNotExist(format!("{filename:?}")))?;
        let first = entries
            .iter()
            .min_by_key(|e| e.num_page)
            .and_then(|e| e.blocs.iter().copied().find(|b| b.is_valid()))
            .ok_or_else(|| AmsdosError::Various(format!("{filename:?} is empty")))?;
        let mut header = *header;
        header.update_checksum();
        let mut content = {
            let nonmut: AmsdosManagerNonMut<'_, D> = (&*self).into();
            nonmut.read_bloc(first)?
        };
        content[..AmsdosHeader::HEADER_SIZE].copy_from_slice(header.as_bytes());
        self.update_bloc(first, &content).map_err(AmsdosError::from)
    }

    pub fn rename(
        &mut self,
        source: AmsdosFileName,
        destination: AmsdosFileName
    ) -> Result<(), AmsdosError> {
        match self.entries_for(source)? {
            Some(entries) => {
                entries.into_iter().for_each(|mut e| {
                    e.file_name = destination;
                    self.update_entry(&e);
                });
                Ok(())
            },
            None => Err(AmsdosError::FileDoesNotExist(format!("{source:?}")))
        }
    }

    pub fn catalog<'mngr: 'dsk>(&'dsk self) -> Result<AmsdosEntries, AmsdosError> {
        let nonmut: AmsdosManagerNonMut<'dsk, D> = self.into();
        nonmut.catalog()
    }

    fn bloc_access_information<'mngr: 'dsk>(
        &'mngr self,
        bloc_idx: BlocIdx
    ) -> Result<BlocAccessInformation, AmsdosError> {
        let nonmut: AmsdosManagerNonMut<'dsk, D> = self.into();
        nonmut.bloc_access_information(bloc_idx)
    }

    pub fn get_file<'mngr: 'dsk, F: Into<AmsdosFileName>>(
        &'mngr self,
        filename: F
    ) -> Result<Option<AmsdosFile>, AmsdosError> {
        let nonmut: AmsdosManagerNonMut<'dsk, D> = self.into();
        nonmut.get_file(filename)
    }

    fn entries_for<'mngr: 'dsk, F: Into<AmsdosFileName>>(
        &'mngr self,
        filename: F
    ) -> Result<Option<Vec<AmsdosEntry>>, AmsdosError> {
        let nonmut: AmsdosManagerNonMut<'dsk, D> = self.into();
        nonmut.entries_for(filename)
    }
}

impl<'dsk, 'mngr: 'dsk, D: Disc> From<&'mngr AmsdosManagerMut<'dsk, D>>
    for AmsdosManagerNonMut<'dsk, D>
{
    fn from(val: &'mngr AmsdosManagerMut<'dsk, D>) -> Self {
        AmsdosManagerNonMut {
            disc: val.disc,
            layout: val.layout,
            head: val.head
        }
    }
}

#[derive(Debug)]
pub struct AmsdosManagerNonMut<'dsk, D: Disc> {
    disc: &'dsk D,
    /// `None`: the one of the disc's AMSDOS format
    layout: Option<AmsdosLayout>,
    head: Head
}

#[allow(missing_docs)]
impl<'dsk, 'mng: 'dsk, D: Disc> AmsdosManagerNonMut<'dsk, D> {
    pub fn dsk(&'mng self) -> &'dsk D {
        self.disc
    }

    pub fn new_from_disc<S: Into<Head>>(disc: &'dsk D, head: S) -> Self {
        Self {
            disc,
            layout: None,
            head: head.into()
        }
    }

    /// A manager of a disc laid out as `layout` says, whatever its sector numbers
    pub fn with_layout<S: Into<Head>>(disc: &'dsk D, head: S, layout: AmsdosLayout) -> Self {
        Self {
            layout: Some(layout),
            ..Self::new_from_disc(disc, head)
        }
    }

    /// Format the disc. Currently it only modifies the catalog
    pub fn format(&mut self) {
        let _catalog = self.catalog();
        unimplemented!();
    }

    /// Return the raw bytes of the Amsdos catalog (2048 bytes = 64 entries * 32 bytes/entry)
    /// This is useful for tools that need to work with the raw catalog data without parsing
    pub fn catalog_slice(&self) -> Result<Vec<u8>, AmsdosError> {
        let layout = self.layout()?;
        let size = layout.directory_entries * 32;
        let mut bytes = Vec::with_capacity(size);
        for n in 0..size / DATA_SECTOR_SIZE {
            let (track, sector_id) = layout.place(n);
            bytes.extend(
                self.disc
                    .sector_read_bytes(self.head, track, sector_id)
                    .ok_or_else(|| {
                        AmsdosError::Various("Unable to read catalog sectors".to_string())
                    })?
            );
        }
        Ok(bytes)
    }

    /// Check if the disc is in DATA format by looking at the first sector of track 0.
    /// `false`, not a panic, if track 0 is unformatted - that is simply "not data format".
    pub fn is_data(&self) -> bool {
        self.disc.track_min_sector(self.head, 0) == Some(0xC1)
    }

    pub fn is_system(&self) -> bool {
        self.disc.track_min_sector(self.head, 0) == Some(0x41)
    }

    /// Check if the disc is in IBM format (sectors &01-&08)
    pub fn is_ibm(&self) -> bool {
        self.disc.track_min_sector(self.head, 0) == Some(0x01)
    }

    /// Where the directory and the blocs are, by the format of the disc
    pub fn layout(&self) -> Result<AmsdosLayout, AmsdosError> {
        let layout = self.layout.or_else(|| AmsdosLayout::of(self.disc, self.head));
        layout.ok_or_else(|| {
            AmsdosError::Various("Disc has no formatted track 0: no AMSDOS layout".to_string())
        })
    }

    /// The blocs no file uses, up to the capacity of the disc
    pub fn free_blocs(&self) -> Result<Vec<BlocIdx>, AmsdosError> {
        let max = self.layout()?.nb_blocs(self.disc);
        Ok(self
            .catalog()?
            .available_blocs()
            .filter(|b| usize::from(b.value()) < max)
            .collect())
    }

    /// The kilobytes free on the disc
    pub fn free_space(&self) -> Result<usize, AmsdosError> {
        Ok(self.free_blocs()?.len() * self.layout()?.block_size() / 1024)
    }

    /// Return the entries of the Amsdos catalog
    pub fn catalog(&self) -> Result<AmsdosEntries, AmsdosError> {
        let mut entries = Vec::new();
        let bytes = self.catalog_slice()?;
        let layout = self.layout()?;

        if bytes.len() < layout.directory_entries * 32 {
            return Err(AmsdosError::Various(format!(
                "Catalog sectors only yielded {} bytes, need {}",
                bytes.len(),
                layout.directory_entries * 32
            )));
        }

        for idx in 0..layout.directory_entries {
            let entry_buffer = &bytes[(idx * 32)..(idx + 1) * 32];
            let entry = AmsdosEntry::from_buffer(idx as u8, array_ref!(entry_buffer, 0, 32));
            entries.push(entry);
        }

        Ok(AmsdosEntries {
            entries,
            block_kilobytes: layout.block_size() / 1024
        })
    }

    /// Print the catalog on screen
    pub fn print_catalog(&self, o: &dyn cpclib_common::event::EventObserver) {
        let entries = match self.catalog() {
            Ok(entries) => entries,
            Err(e) => {
                o.emit_stderr(&format!("Unable to read the catalog: {e}\n"));
                return;
            }
        };
        for entry in entries.visible_entries() {
            if !entry.is_erased() && !entry.is_system() {
                o.emit_stdout(&format!("{}\n", entry.format()));
            }
        }
    }

    /// Retrieve the AmsdosEntry dedidacted to the specific file
    fn entries_for<F: Into<AmsdosFileName>>(
        &self,
        filename: F
    ) -> Result<Option<Vec<AmsdosEntry>>, AmsdosError> {
        let filename = filename.into();
        let mut entries = self
            .catalog()?
            .for_file(&filename)
            .map(Clone::clone)
            .collect::<Vec<_>>();
        // the content is in the order of the extents, not of the directory
        entries.sort_by_key(|entry| entry.num_page);
        if entries.is_empty() {
            Ok(None)
        }
        else {
            Ok(Some(entries))
        }
    }

    fn read_entries(&self, entries: &[AmsdosEntry]) -> Result<Vec<u8>, AmsdosError> {
        let mut content = Vec::new();
        for entry in entries {
            content.extend(self.read_entry(entry)?);
        }
        Ok(content)
    }

    /// Return the file if it exists
    pub fn get_file<F: Into<AmsdosFileName>>(
        &self,
        filename: F
    ) -> Result<Option<AmsdosFile>, AmsdosError> {
        // Collect the entries for the given file
        let entries = match self.entries_for(filename)? {
            Some(entries) => entries,
            None => return Ok(None)
        };

        //     println!("{:?}", &entries);

        // Retreive the binary data
        let content = self.read_entries(&entries)?;
        let mut file = AmsdosFile::from_buffer(&content);
        file.shrink_content_to_fit_header_size();

        Ok(Some(file))
    }

    /// Returns a Vec<u8> of the right size by padding 0
    pub fn padding(data: &[u8], size: usize) -> Vec<u8> {
        if data.len() == size {
            data.to_vec()
        }
        else if data.len() > size {
            unreachable!()
        }
        else {
            let _missing = size - data.len();
            let mut data = data.to_vec();
            data.resize(size, 0);
            data
        }
    }

    /// Returns the appropriate information to access the bloc
    /// Blindly stolen to iDSK
    fn bloc_access_information(
        &self,
        bloc_idx: BlocIdx
    ) -> Result<BlocAccessInformation, AmsdosError> {
        if !bloc_idx.is_valid() {
            return Err(AmsdosError::Various(format!(
                "Corrupted disc: {bloc_idx:?} is not a bloc of a file"
            )));
        }

        let layout = self.layout()?;
        let per_bloc = usize::from(layout.block_sectors);
        let first = usize::from(bloc_idx.value()) * per_bloc;
        let sectors = (first..first + per_bloc)
            .map(|n| layout.place(n))
            .collect::<Vec<_>>();

        let last_track = sectors.last().map_or(0, |&(track, _)| track);
        if last_track > self.disc.nb_tracks_per_head().saturating_sub(1) {
            return Err(AmsdosError::Various(format!(
                "Need to format track. [{:?}] => {} > {}",
                bloc_idx,
                last_track,
                self.disc.nb_tracks_per_head().saturating_sub(1)
            )));
        }

        Ok(sectors)
    }

    /// Read the content of the given bloc
    pub fn read_bloc(&self, bloc_idx: BlocIdx) -> Result<Vec<u8>, AmsdosError> {
        let block_size = self.layout()?.block_size();
        let mut content = Vec::with_capacity(block_size);
        for (track, sector_id) in self.bloc_access_information(bloc_idx)? {
            content.extend(
                self.disc
                    .sector_read_bytes(self.head, track, sector_id)
                    .ok_or_else(|| {
                        AmsdosError::Various(format!("Unable to read sector {track}/{sector_id}"))
                    })?
            );
        }

        if content.len() != block_size {
            return Err(AmsdosError::Various(format!(
                "Corrupted disc: bloc sectors total {} bytes, expected {block_size}",
                content.len()
            )));
        }

        Ok(content)
    }

    /// Read the content of the given entry
    pub fn read_entry(&self, entry: &AmsdosEntry) -> Result<Vec<u8>, AmsdosError> {
        let layout = self.layout()?;
        let mut content = Vec::new();
        for bloc_idx in entry.blocs_in(&layout) {
            content.extend(self.read_bloc(*bloc_idx)?);
        }
        // the records of the entry (128 bytes each), not the end of its last bloc
        content.truncate(entry.records(&layout) * 128);
        Ok(content)
    }
}

/// http://www.cpcwiki.eu/index.php/AMSDOS_Header
#[derive(Clone, Copy)]
#[allow(missing_docs)]
pub struct AmsdosHeader {
    content: [u8; Self::HEADER_SIZE]
}

impl AmsdosHeader {
    pub const HEADER_SIZE: usize = 128;
}
impl std::fmt::Debug for AmsdosHeader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "File: {:?}", self.amsdos_filename())?;
        writeln!(f, "Type: {:?}", self.file_type())?;
        writeln!(f, "Size 0x{:x}", self.file_length())?;
        writeln!(f, "Loading address 0x{:x}", self.loading_address())?;
        writeln!(f, "Execution address 0x{:x}", self.execution_address())?;
        writeln!(f, "Checksum 0x{:x}", self.checksum())?;
        writeln!(f, "Checksum valid {}", self.represent_a_valid_file())?;
        Ok(())
    }
}

impl PartialEq for AmsdosHeader {
    fn eq(&self, other: &Self) -> bool {
        self.content[..68] == other.content[..68]
    }
}

#[allow(missing_docs)]
impl AmsdosHeader {
    /// Generate a header for binary file
    pub fn compute_binary_header(
        filename: &AmsdosFileName,
        loading_address: u16,
        execution_address: u16,
        data: &[u8]
    ) -> AmsdosHeader {
        AmsdosHeader::build_header(
            filename,
            AmsdosFileType::Binary,
            loading_address,
            execution_address,
            data.len() as u16
        )
    }

    /// Generate a header for a basic file
    pub fn compute_basic_header(filename: &AmsdosFileName, data: &[u8]) -> AmsdosHeader {
        AmsdosHeader::build_header(
            filename,
            AmsdosFileType::Basic,
            0x0170,
            0x0000,
            data.len() as _
        )
    }

    /// XXX currently untested
    pub fn build_header(
        filename: &AmsdosFileName,
        file_type: AmsdosFileType,
        loading_address: u16,
        execution_address: u16,
        data_len: u16
    ) -> Self {
        let mut content = Self { content: [0; 128] };

        content.set_amsdos_filename(filename);
        content.set_file_type(file_type);
        content.set_loading_address(loading_address);
        content.set_file_length(data_len);
        content.set_execution_address(execution_address);
        content.update_checksum();

        content
    }

    pub fn from_buffer(buffer: &[u8]) -> Self {
        Self {
            content: *array_ref!(buffer, 0, 128)
        }
    }

    pub fn set_user(&mut self, user: u8) -> &mut Self {
        self.content[0] = user;
        self
    }

    pub fn user(&self) -> u8 {
        self.content[0]
    }

    pub fn set_amsdos_filename(&mut self, filename: &AmsdosFileName) -> &mut Self {
        self.set_user(filename.user());
        self.set_filename(filename.filename_header_format());
        self.set_extension(filename.extension_header_format());
        self
    }

    /// Return the filename if possible
    pub fn amsdos_filename(&self) -> Result<AmsdosFileName, AmsdosError> {
        AmsdosFileName::new_incorrect_case(self.user(), &self.filename(), &self.extension())
    }

    pub fn set_filename(&mut self, filename: &[u8; 8]) -> &mut Self {
        for (idx, val) in filename.iter().enumerate() {
            self.content[1 + idx] = *val;
        }
        self
    }

    pub fn filename(&self) -> String {
        self.content[1..9]
            .iter()
            .filter_map(|&c| if c == b' ' { None } else { Some(c as char) })
            .collect::<String>()
    }

    pub fn set_extension(&mut self, extension: &[u8; 3]) -> &mut Self {
        for (idx, val) in extension.iter().enumerate() {
            self.content[9 + idx] = *val;
        }
        self
    }

    pub fn extension(&self) -> String {
        self.content[9..(9 + 3)]
            .iter()
            .filter_map(|&c| if c == b' ' { None } else { Some(c as char) })
            .collect::<String>()
    }

    pub fn set_file_type(&mut self, file_type: AmsdosFileType) -> &mut Self {
        self.content[18] = file_type as u8;
        self
    }

    pub fn file_type(&self) -> Result<AmsdosFileType, AmsdosError> {
        self.content[18].try_into()
    }

    /// The type byte as stored: bit 0 protected, bits 1-3 the kind (0 BASIC, 1 binary,
    /// 2 screen image, 3 ASCII), so values [`AmsdosFileType`] does not name are kept
    pub fn file_type_value(&self) -> u8 {
        self.content[18]
    }

    pub fn set_file_type_value(&mut self, value: u8) -> &mut Self {
        self.content[18] = value;
        self
    }

    /// A name for the type byte (`Binary`, `Protected BASIC`, `Screen image`...)
    pub fn file_type_name(&self) -> String {
        let value = self.file_type_value();
        let kind = match (value >> 1) & 7 {
            0 => "BASIC",
            1 => "Binary",
            2 => "Screen image",
            3 => "ASCII",
            _ => "Unknown"
        };
        if value & 1 != 0 {
            format!("Protected {kind}")
        }
        else {
            kind.to_owned()
        }
    }

    pub fn set_loading_address(&mut self, address: u16) -> &mut Self {
        self.set_16bits_value(address, 21)
    }

    pub fn loading_address(&self) -> u16 {
        self.get_16bits_value(21)
    }

    pub fn set_file_length(&mut self, length: u16) -> &mut Self {
        self.set_16bits_value(length, 24);
        self.content[64] = self.content[24];
        self.content[65] = self.content[25];
        self.content[66] = 0;
        self
    }

    pub fn file_length(&self) -> u16 {
        self.get_16bits_value(24)
    }

    pub fn file_length2(&self) -> u16 {
        self.get_16bits_value(64)
    }

    pub fn set_execution_address(&mut self, execution_address: u16) -> &mut Self {
        self.set_16bits_value(execution_address, 26)
    }

    pub fn execution_address(&self) -> u16 {
        self.get_16bits_value(26)
    }

    #[allow(clippy::identity_op)]
    fn set_16bits_value(&mut self, value: u16, at: usize) -> &mut Self {
        self.content[at + 0] = (value % 256) as u8;
        self.content[at + 1] = (value / 256) as u8;
        self
    }

    #[allow(clippy::identity_op)]
    fn get_16bits_value(&self, at: usize) -> u16 {
        let low = u16::from(self.content[at + 0]);
        let high = u16::from(self.content[at + 1]);

        256 * high + low
    }

    pub fn checksum(&self) -> u16 {
        self.get_16bits_value(67)
    }

    pub fn update_checksum(&mut self) -> &mut Self {
        let checksum = self.compute_checksum();
        self.set_16bits_value(checksum, 67);
        self
    }

    pub fn compute_checksum(&self) -> u16 {
        self.content[0..=66]
            .iter()
            .map(|&b| u16::from(b))
            .sum::<u16>()
    }

    /// Checks if the stored checksum correspond to the expected checksum
    pub fn is_checksum_valid(&self) -> bool {
        self.checksum() == self.compute_checksum()
    }

    /// Checks if the data correcpons to a file
    pub fn represent_a_valid_file(&self) -> bool {
        self.is_checksum_valid() && self.checksum() != 0 && self.amsdos_filename().is_ok()
    }

    /// Checks if it is really the header of a file of `file_size` bytes, header included: its
    /// checksum and its length are right. The name is not checked, because Orgams writes anything
    /// there.
    pub fn is_header_of(&self, file_size: usize) -> bool {
        // 128 null bytes have a right checksum
        self.is_checksum_valid()
            && self.checksum() != 0
            && usize::from(self.file_length()) + Self::HEADER_SIZE == file_size
    }

    pub fn as_bytes(&self) -> &[u8; 128] {
        &self.content
    }
}

/// Encode an amsdos file.
#[derive(Clone, PartialEq, Debug)]
#[allow(missing_docs)]
pub struct AmsdosFile {
    // header + content for Amsdos files
    // content for Ascii files
    all_data: Vec<u8>,
    binary_filename: Option<AmsdosFileName>
}

#[allow(missing_docs)]
impl AmsdosFile {
    /// Create a binary file and add build the header accordingly to the arguments
    pub fn binary_file_from_buffer(
        filename: &AmsdosFileName,
        loading_address: u16,
        execution_address: u16,
        data: &[u8]
    ) -> Result<Self, AmsdosError> {
        let header = AmsdosHeader::build_header(
            filename,
            AmsdosFileType::Binary,
            loading_address,
            execution_address,
            data.len() as _
        );

        Self::from_header_and_buffer(header, data)
    }

    pub fn from_header_and_buffer(header: AmsdosHeader, data: &[u8]) -> Result<Self, AmsdosError> {
        if data.len() > 0x10000 {
            return Err(AmsdosError::FileLargerThan64Kb);
        }

        let mut all_data = Vec::new();
        all_data.extend(header.as_bytes());
        all_data.extend(data);

        Ok(Self {
            all_data,
            binary_filename: None
        })
    }

    pub fn basic_file_from_buffer(
        filename: &AmsdosFileName,
        data: &[u8]
    ) -> Result<Self, AmsdosError> {
        let header = AmsdosHeader::build_header(
            filename,
            AmsdosFileType::Basic,
            0x0170,
            0x0000,
            data.len() as _
        );

        Self::from_header_and_buffer(header, data)
    }

    pub fn ascii_file_from_buffer_with_name(filename: &AmsdosFileName, data: &[u8]) -> Self {
        Self {
            all_data: data.to_vec(),
            binary_filename: Some(*filename)
        }
    }

    /// Create a file from its potential header and content
    pub fn from_buffer(data: &[u8]) -> Self {
        Self {
            all_data: data.to_vec(),
            binary_filename: None
        }
    }

    pub fn from_buffer_with_name(data: &[u8], binary_filename: AmsdosFileName) -> Self {
        Self {
            all_data: data.to_vec(),
            binary_filename: Some(binary_filename)
        }
    }

    pub fn is_ascii(&self) -> bool {
        self.header().is_none()
    }

    pub fn is_binary(&self) -> bool {
        self.header()
            .map(|h| h.file_type() == Ok(AmsdosFileType::Binary))
            .unwrap_or(false)
    }

    pub fn is_basic(&self) -> bool {
        self.header()
            .map(|h| h.file_type() == Ok(AmsdosFileType::Basic))
            .unwrap_or(false)
    }

    pub fn is_protected(&self) -> bool {
        self.header()
            .map(|h| h.file_type() == Ok(AmsdosFileType::Protected))
            .unwrap_or(false)
    }

    /// Read a file from disc and succeed if there is no io error and if the header if correct
    pub fn open_valid<P: AsRef<Utf8Path>>(path: P) -> Result<Self, AmsdosError> {
        let mut f = File::open(path.as_ref())?;
        let mut content = Vec::new();
        f.read_to_end(&mut content)?;

        Ok(Self::from_buffer(&content))
    }

    pub fn open_valid_ascii<P: AsRef<Utf8Path>>(
        path: P
    ) -> Result<(Self, AmsdosFileName), AmsdosError> {
        let p = path.as_ref();
        let mut f = File::open(p)?;
        let mut content = Vec::new();
        f.read_to_end(&mut content)?;

        let extension = p.extension().unwrap_or("");
        let filename = p.file_stem().unwrap_or("");
        let filename = AmsdosFileName::new_incorrect_case(0, filename, extension)?;
        Ok((
            Self::ascii_file_from_buffer_with_name(&filename, &content),
            filename
        ))
    }

    pub fn amsdos_filename(&self) -> Option<Result<AmsdosFileName, AmsdosError>> {
        match self.header() {
            Some(header) => Some(header.amsdos_filename()),
            None => self.binary_filename.map(Ok)
        }
    }

    /// Return an iterator on the full content of the file: header + content
    pub fn header_and_content(&self) -> &[u8] {
        &self.all_data
    }

    /// Return an header if the checksum is valid
    pub fn header(&self) -> Option<AmsdosHeader> {
        if self.all_data.len() > 128 {
            let header = AmsdosHeader::from_buffer(&self.all_data[..128]);
            if header.is_checksum_valid() {
                Some(header)
            }
            else {
                None
            }
        }
        else {
            None
        }
    }

    /// Return the content for no nascii files, everything for the others
    pub fn content(&self) -> &[u8] {
        if self.is_ascii() {
            self.header_and_content()
        }
        else {
            &self.all_data[128..]
        }
    }

    /// Files are read from disc by chunks of the size of 2 sectors.
    /// This method removes the extra unecessary bytes.
    /// it works only for not ascii files
    pub fn shrink_content_to_fit_header_size(&mut self) {
        if let Some(header) = self.header() {
            let size = header.file_length() as usize;
            assert!(
                size + 128 <= self.all_data.len(),
                "Header is invalid. File content has a size of {}, whereas header specify {}",
                self.all_data.len(),
                size
            );
            self.all_data.resize(size + 128, 0);
        }
        else {
            // nothing to do
        }
    }

    /// Save the file at the given path (header and data)
    pub fn save_in_folder<P: AsRef<Utf8Path>>(
        &self,
        folder: P,
        o: &dyn cpclib_common::event::EventObserver
    ) -> std::io::Result<()> {
        use std::io::Write;

        let folder = folder.as_ref();
        let fname = self.amsdos_filename().unwrap().unwrap().filename();
        o.emit_stdout(&format!("Will write in {fname}\n"));
        let mut file = File::create(folder.join(fname))?;
        file.write_all(self.content())?;
        Ok(())
    }
}
