//! CRO files: containers of ROMs for the Amstrad CPC, of every generation.
//!
//! The format is that of <https://github.com/Logon-System/CRO-Format>: a RIFF file of the type
//! `CRO `, made of groups (`GRRO`), made themselves of ROMs (`ROM `). A group is the unit of
//! selection: what a cartridge port shows, or the set of ROMs of a CPC. The file says what the ROMs
//! are, never how a machine reaches them.
//!
//! ```
//! use cpclib_cro::{Cro, Group, Rom, RomKind};
//!
//! let mut set = Group::new(0, "My set");
//! set.roms.push(Rom::new(RomKind::Low, 0, 0, "OS", vec![0; 0x4000]));
//! set.roms.push(Rom::new(RomKind::High, 7, 1, "AMSDOS", vec![0; 0x4000]));
//! let cro = Cro::from(vec![set]);
//!
//! let again = Cro::from_buffer(&cro.to_bytes()).unwrap();
//! assert_eq!(again.groups[0].upper_rom(7).unwrap().name, "AMSDOS");
//! ```
//!
//! A CRO may be compressed, as a whole, in an LZ4 frame (what the `lz4` program writes):
//! [`Cro::to_compressed_bytes`] makes one, and what reads a CRO takes both.

use std::fmt::{self, Display};

use cpclib_common::camino::Utf8Path;
use cpclib_common::riff::{RiffChunk, RiffCode};
use cpclib_cpr::{CartridgeBank, Cpr};

mod info;
mod layout;
mod lz4;
mod machines;

pub use layout::{Layout, PlacedGroup, Status, Window};
pub use machines::Machines;

/// The size of a page: what a physical number counts.
pub const PAGE: usize = 0x4000;
/// The mask of a group that has none.
pub const NO_MASK: u32 = u32::MAX;
/// The mask of what a cartridge port reaches: 19 bits, 512 KB.
pub const CARTRIDGE_MASK: u32 = 0x7FFFF;
/// The pages a cartridge port reaches.
pub const CARTRIDGE_PAGES: u32 = 32;

const FORM: &[u8; 4] = b"CRO ";
/// The longest CRO a compressed file may hold: a small file must not fill the memory.
const LONGEST: u64 = 256 << 20;

/// What a ROM is for (`RTYP`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RomKind {
    /// Read at `&0000` (the firmware).
    Low,
    /// Read at `&C000`, selected by its logical number.
    High,
    /// A page of a cartridge, or of a board that places its pages anywhere.
    Bankable,
    /// The ROM of a Multiface II.
    Multiface2,
    /// A number the format does not define.
    Other(u32)
}

impl From<u32> for RomKind {
    fn from(code: u32) -> Self {
        match code {
            0 => Self::Low,
            1 => Self::High,
            2 => Self::Bankable,
            3 => Self::Multiface2,
            other => Self::Other(other)
        }
    }
}

impl From<RomKind> for u32 {
    fn from(kind: RomKind) -> Self {
        match kind {
            RomKind::Low => 0,
            RomKind::High => 1,
            RomKind::Bankable => 2,
            RomKind::Multiface2 => 3,
            RomKind::Other(other) => other
        }
    }
}

impl Display for RomKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Low => f.write_str("low"),
            Self::High => f.write_str("high"),
            Self::Bankable => f.write_str("bankable"),
            Self::Multiface2 => f.write_str("mf2"),
            Self::Other(code) => write!(f, "unknown ({code})")
        }
    }
}

/// A ROM of a group (`ROM `).
#[derive(Clone, Debug, PartialEq)]
pub struct Rom {
    /// What it is called (`RID `); empty when the file does not say.
    pub name: String,
    /// What it is for (`RTYP`), when the file says.
    pub kind: Option<RomKind>,
    /// The number the CPC selects it by (`RLOG`, 0 to 255), when the file says.
    pub logical: Option<u32>,
    /// Its page in the group (`RPHY`); its rank in the group when the file does not say
    /// ([`Group::placed`]).
    pub physical: Option<u32>,
    /// Its bytes (`RDT `).
    pub data: Vec<u8>,
    /// The chunks of the file this crate does not know.
    pub extra: Vec<RiffChunk>
}

impl Rom {
    pub fn new(
        kind: RomKind,
        logical: u32,
        physical: u32,
        name: impl Into<String>,
        data: Vec<u8>
    ) -> Self {
        Self {
            name: name.into(),
            kind: Some(kind),
            logical: Some(logical),
            physical: Some(physical),
            data,
            extra: Vec::new()
        }
    }

    fn read(data: &[u8]) -> Result<Self, String> {
        let mut rom = Self {
            name: String::new(),
            kind: None,
            logical: None,
            physical: None,
            data: Vec::new(),
            extra: Vec::new()
        };
        for chunk in chunks(data) {
            let (code, data) = chunk?;
            match code.as_ref() {
                b"RID " => rom.name = text(data),
                b"RTYP" => rom.kind = value(data).map(RomKind::from).or(rom.kind),
                b"RLOG" => rom.logical = value(data).or(rom.logical),
                b"RPHY" => rom.physical = value(data).or(rom.physical),
                b"RDT " => rom.data = data.to_vec(),
                _ => rom.extra.push(RiffChunk::new(code, data.to_vec()))
            }
        }
        Ok(rom)
    }

    fn write(&self, out: &mut Vec<u8>) {
        nested(out, b"ROM ", |out| {
            if !self.name.is_empty() {
                chunk(out, b"RID ", self.name.as_bytes());
            }
            for (code, value) in [
                (b"RTYP", self.kind.map(u32::from)),
                (b"RLOG", self.logical),
                (b"RPHY", self.physical)
            ] {
                if let Some(value) = value {
                    chunk(out, code, &value.to_le_bytes());
                }
            }
            chunk(out, b"RDT ", &self.data);
            extra(out, &self.extra);
        });
    }
}

/// A group of ROMs (`GRRO`): what is chosen when a CRO is used.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    /// Its number (`GNUM`); its rank in the file when the file does not say.
    pub number: u32,
    /// What it is called (`GLBL`); empty when the file does not say.
    pub label: String,
    /// The mask of the addresses read in it (`GMSK`): a memory smaller than what is addressed is
    /// seen several times. [`NO_MASK`] when the file does not say.
    pub mask: u32,
    /// The machines it is meant for (`GTGT`, a proposal of the format); none when the file does not
    /// say. A preference of its author: no reason to refuse it on another machine.
    pub machines: Machines,
    pub roms: Vec<Rom>,
    /// The chunks of the file this crate does not know.
    pub extra: Vec<RiffChunk>
}

impl Group {
    pub fn new(number: u32, label: impl Into<String>) -> Self {
        Self {
            number,
            label: label.into(),
            mask: NO_MASK,
            machines: Machines::default(),
            roms: Vec::new(),
            extra: Vec::new()
        }
    }

    /// The group as the cartridge `cpr`, under the numbers the ROM manager of the format gives.
    pub fn from_cpr(number: u32, label: impl Into<String>, cpr: &Cpr) -> Self {
        let mut group = Self::new(number, label);
        group.mask = CARTRIDGE_MASK;
        group.roms = cpr
            .banks()
            .iter()
            .map(|bank| {
                let page = u32::from(bank.number());
                Rom::new(
                    RomKind::Bankable,
                    Self::logical_of_page(page),
                    page,
                    CartridgeBank::code_for(bank.number()),
                    bank.data().to_vec()
                )
            })
            .collect();
        group
    }

    /// The logical number of the page `page` of a cartridge: AMSDOS is in its page 3, all the others
    /// stand for the BASIC.
    pub fn logical_of_page(page: u32) -> u32 {
        if page == 3 { 7 } else { 1 }
    }

    /// The cartridge the group makes: an error when it has pages a cartridge does not reach, or two
    /// ROMs in the same page.
    pub fn to_cpr(&self) -> Result<Cpr, String> {
        let mut cpr = Cpr::empty();
        for (page, data) in self.pages()? {
            if page >= CARTRIDGE_PAGES {
                return Err(format!(
                    "page {page} of group {}: a CPR has {CARTRIDGE_PAGES} of them",
                    self.number
                ));
            }
            let chunk = RiffChunk::new(CartridgeBank::code_for(page as u8), data.to_vec());
            cpr.add_bank(chunk.try_into()?);
        }
        Ok(cpr)
    }

    /// Its ROMs, each with its page: the one the file says, else its rank.
    pub fn placed(&self) -> impl Iterator<Item = (u32, &Rom)> {
        self.roms
            .iter()
            .enumerate()
            .map(|(rank, rom)| (rom.physical.unwrap_or(rank as u32), rom))
    }

    /// The pages it has, in order, with their bytes: a ROM longer than a page takes several. An
    /// error when two ROMs are in the same page.
    pub fn pages(&self) -> Result<Vec<(u32, &[u8])>, String> {
        let mut pages: Vec<(u32, &[u8])> = Vec::new();
        for (first, rom) in self.placed() {
            for (page, data) in (first..).zip(rom.data.chunks(PAGE)) {
                pages.push((page, data));
            }
        }
        pages.sort_by_key(|(page, _)| *page);
        match pages.windows(2).find(|pair| pair[0].0 == pair[1].0) {
            Some(pair) => {
                Err(format!(
                    "two ROMs in page {} of group {}",
                    pair[0].0, self.number
                ))
            },
            None => Ok(pages)
        }
    }

    /// How many pages it takes, holes included.
    pub fn span(&self) -> u64 {
        self.placed()
            .filter(|(_, rom)| !rom.data.is_empty())
            .map(|(page, rom)| u64::from(page) + rom.data.len().div_ceil(PAGE) as u64)
            .max()
            .unwrap_or(0)
    }

    /// Whether it is a cartridge: made of bankable ROMs, or of ROMs whose kind is not said. A group
    /// of low, high and Multiface ROMs is the set of a CPC.
    pub fn is_cartridge(&self) -> bool {
        self.roms
            .iter()
            .all(|rom| rom.kind.is_none_or(|kind| kind == RomKind::Bankable))
            || self
                .roms
                .iter()
                .any(|rom| rom.kind == Some(RomKind::Bankable))
    }

    fn of_kind(&self, kind: RomKind) -> impl Iterator<Item = &Rom> {
        self.roms.iter().filter(move |rom| rom.kind == Some(kind))
    }

    /// The first of its low ROMs: the firmware of a set.
    pub fn lower_rom(&self) -> Option<&Rom> {
        self.of_kind(RomKind::Low).next()
    }

    /// The first of its high ROMs of the logical number `number`.
    pub fn upper_rom(&self, number: u32) -> Option<&Rom> {
        self.of_kind(RomKind::High)
            .find(|rom| rom.logical.unwrap_or(0) == number)
    }

    /// Its high ROMs, each with its logical number.
    pub fn upper_roms(&self) -> impl Iterator<Item = (u32, &Rom)> {
        self.of_kind(RomKind::High)
            .map(|rom| (rom.logical.unwrap_or(0), rom))
    }

    /// The ROM of its Multiface II.
    pub fn multiface_rom(&self) -> Option<&Rom> {
        self.of_kind(RomKind::Multiface2).next()
    }

    /// Its label, or its number when it has none.
    pub fn title(&self) -> String {
        if self.label.is_empty() {
            format!("Group {}", self.number)
        }
        else {
            self.label.clone()
        }
    }

    /// What is wrong in it: what a machine would silently lose.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.roms.is_empty() {
            problems.push("no ROM".to_owned());
        }
        for (rank, rom) in self.roms.iter().enumerate() {
            if rom.data.is_empty() {
                problems.push(format!("ROM {rank} ({}) is empty", rom.name));
            }
            if let Some(logical) = rom.logical.filter(|logical| *logical > 255) {
                problems.push(format!(
                    "ROM {rank} ({}): logical number {logical}",
                    rom.name
                ));
            }
            if let Some(RomKind::Other(code)) = rom.kind {
                problems.push(format!("ROM {rank} ({}): type {code}", rom.name));
            }
            // (the pages of a cartridge share theirs)
            let same = |other: &&Rom| {
                other.kind == rom.kind
                    && other.logical.unwrap_or(0) == rom.logical.unwrap_or(0)
                    && matches!(rom.kind, Some(RomKind::Low | RomKind::High))
            };
            if let Some(first) = self.roms[..rank].iter().find(same) {
                problems.push(format!(
                    "ROM {rank} ({}): the {} ROM {} is already {}",
                    rom.name,
                    rom.kind.expect("a kind"),
                    rom.logical.unwrap_or(0),
                    first.name
                ));
            }
        }
        // (a set of ROMs is not read by page: many files leave the same one everywhere)
        if self.is_cartridge()
            && let Err(two) = self.pages()
        {
            problems.push(two);
        }
        problems
    }

    fn read(rank: usize, data: &[u8]) -> Result<Self, String> {
        let mut group = Self::new(rank as u32, "");
        for chunk in chunks(data) {
            let (code, data) = chunk?;
            match code.as_ref() {
                b"GNUM" => group.number = value(data).unwrap_or(group.number),
                b"GLBL" => group.label = text(data),
                b"GMSK" => group.mask = value(data).unwrap_or(group.mask),
                b"GTGT" => group.machines = value(data).map_or(group.machines, Machines::from),
                b"ROM " => group.roms.push(Rom::read(data)?),
                _ => group.extra.push(RiffChunk::new(code, data.to_vec()))
            }
        }
        Ok(group)
    }

    fn write(&self, out: &mut Vec<u8>) {
        nested(out, b"GRRO", |out| {
            chunk(out, b"GNUM", &self.number.to_le_bytes());
            if !self.label.is_empty() {
                chunk(out, b"GLBL", self.label.as_bytes());
            }
            chunk(out, b"GMSK", &self.mask.to_le_bytes());
            if self.machines != Machines::default() {
                chunk(out, b"GTGT", &u32::from(self.machines).to_le_bytes());
            }
            for rom in &self.roms {
                rom.write(out);
            }
            extra(out, &self.extra);
        });
    }
}

/// A CRO file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cro {
    pub groups: Vec<Group>,
    /// The chunks of the file this crate does not know.
    pub extra: Vec<RiffChunk>
}

impl From<Vec<Group>> for Cro {
    fn from(groups: Vec<Group>) -> Self {
        Self {
            groups,
            extra: Vec::new()
        }
    }
}

impl Cro {
    /// Whether `data` starts as a CRO does. (One that is compressed is known only once it is
    /// uncompressed.)
    pub fn is_cro(data: &[u8]) -> bool {
        data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == FORM
    }

    /// The CRO of `data`, compressed or not.
    pub fn from_buffer(data: &[u8]) -> Result<Self, String> {
        if lz4::is_frame(data) {
            return Self::from_buffer(&uncompressed(data)?);
        }
        if !Self::is_cro(data) {
            return Err("not a CRO file".to_owned());
        }
        // what the header says to be the end, or the end of the file when it says more
        let end = u32::from_le_bytes(data[4..8].try_into().expect("four bytes")) as usize;
        let end = end.saturating_add(8).clamp(12, data.len());
        let mut cro = Self::default();
        for chunk in chunks(&data[12..end]) {
            let (code, data) = chunk?;
            match code.as_ref() {
                b"GRRO" => {
                    let group = Group::read(cro.groups.len(), data)?;
                    cro.groups.push(group);
                },
                _ => cro.extra.push(RiffChunk::new(code, data.to_vec()))
            }
        }
        if cro.groups.is_empty() {
            return Err("no group in the CRO".to_owned());
        }
        Ok(cro)
    }

    pub fn load<P: AsRef<Utf8Path>>(filename: P) -> Result<Self, String> {
        let data = fs_err::read(filename.as_ref()).map_err(|e| e.to_string())?;
        Self::from_buffer(&data)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        nested(&mut out, b"RIFF", |out| {
            out.extend(FORM);
            for group in &self.groups {
                group.write(out);
            }
            extra(out, &self.extra);
        });
        out
    }

    /// The file in an LZ4 frame: its ROMs are compressed together, what they share is there once.
    pub fn to_compressed_bytes(&self) -> Vec<u8> {
        lz4::packed(&self.to_bytes())
    }

    pub fn save<P: AsRef<Utf8Path>>(&self, filename: P) -> Result<(), std::io::Error> {
        fs_err::write(filename.as_ref(), self.to_bytes())
    }

    /// The first of its groups of the number `number`.
    pub fn group(&self, number: u32) -> Option<&Group> {
        self.groups.iter().find(|group| group.number == number)
    }

    pub fn group_mut(&mut self, number: u32) -> Option<&mut Group> {
        self.groups.iter_mut().find(|group| group.number == number)
    }

    /// The group to start with: the one numbered 0, else the first.
    pub fn first_group(&self) -> Option<&Group> {
        self.group(0).or_else(|| self.groups.first())
    }

    /// The first number no group has.
    pub fn free_number(&self) -> u32 {
        (0..)
            .find(|number| self.group(*number).is_none())
            .expect("less than 2^32 groups")
    }

    /// What is wrong in it, each with the number of its group.
    pub fn problems(&self) -> Vec<(u32, String)> {
        let mut problems = Vec::new();
        for (rank, group) in self.groups.iter().enumerate() {
            if self.groups[..rank].iter().any(|g| g.number == group.number) {
                problems.push((group.number, "another group has its number".to_owned()));
            }
            problems.extend(group.problems().into_iter().map(|p| (group.number, p)));
        }
        problems
    }
}

fn uncompressed(data: &[u8]) -> Result<Vec<u8>, String> {
    let plain = lz4::unpacked(data, LONGEST)?;
    // (and not a frame in a frame: a few bytes would uncompress for ever)
    if Cro::is_cro(&plain) {
        Ok(plain)
    }
    else {
        Err("no CRO in the LZ4 frame".to_owned())
    }
}

/// The chunks of `data`, one after the other; what is cut short ends them with an error.
fn chunks(mut data: &[u8]) -> impl Iterator<Item = Result<(RiffCode, &[u8]), String>> {
    std::iter::from_fn(move || {
        if data.is_empty() {
            return None;
        }
        Some(RiffChunk::split(data).map(|(code, chunk, rest)| {
            data = rest;
            (code, chunk)
        }))
        .inspect(|chunk| {
            if chunk.is_err() {
                data = &[];
            }
        })
    })
}

/// A number: four bytes, or none of ours.
fn value(data: &[u8]) -> Option<u32> {
    data.try_into().ok().map(u32::from_le_bytes)
}

/// A text of the file: some end theirs with a zero, or fill it with some.
fn text(data: &[u8]) -> String {
    String::from_utf8_lossy(data)
        .trim_end_matches('\0')
        .to_owned()
}

/// Writes the chunk `code`, padded to an even size.
fn chunk(out: &mut Vec<u8>, code: &[u8; 4], data: &[u8]) {
    nested(out, code, |out| out.extend(data));
}

/// Writes the chunk `code` of what `content` writes.
fn nested(out: &mut Vec<u8>, code: &[u8; 4], content: impl FnOnce(&mut Vec<u8>)) {
    out.extend(code);
    let at = out.len();
    out.extend([0; 4]);
    content(out);
    let size = (out.len() - at - 4) as u32;
    out[at..at + 4].copy_from_slice(&size.to_le_bytes());
    if size % 2 == 1 {
        out.push(0);
    }
}

fn extra(out: &mut Vec<u8>, extra: &[RiffChunk]) {
    for unknown in extra {
        chunk(out, unknown.code(), unknown.data());
    }
}
