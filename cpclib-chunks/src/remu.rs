use std::fmt::Display;
use std::ops::Deref;

use cpclib_common::riff::{RiffChunk, RiffCode, RiffLen};
use delegate::delegate;
use strum::{EnumString, IntoStaticStr};

#[nutype::nutype(
    validate(len_char_max = 127),
    default = "",
    derive(AsRef, Default, Debug, Clone, PartialEq)
)]
pub struct String127(String);

#[derive(Debug, PartialEq, Eq, Clone, Hash, PartialOrd, Ord, IntoStaticStr, EnumString)]
#[strum(serialize_all = "UPPERCASE", ascii_case_insensitive)]
pub enum RemuBreakPointType {
    #[strum(serialize = "EXEC")]
    #[strum(serialize = "EXECUTE")]
    #[strum(to_string = "EXEC")]
    Exec,
    IO,
    #[strum(serialize = "MEM")]
    #[strum(serialize = "MEMORY")]
    #[strum(to_string = "MEM")]
    Mem
}

#[derive(Debug, PartialEq, Eq, Clone, Hash, PartialOrd, Ord, IntoStaticStr, EnumString)]
#[strum(serialize_all = "UPPERCASE", ascii_case_insensitive)]
pub enum RemuBreakPointAccessMode {
    #[strum(serialize = "R")]
    #[strum(serialize = "READ")]
    Read,
    #[strum(serialize = "READWRITE")]
    #[strum(serialize = "RW")]
    #[strum(to_string = "RW")]
    ReadWrite,
    #[strum(serialize = "W")]
    #[strum(serialize = "WRITE")]
    Write
}

#[derive(Debug, PartialEq, Eq, Clone, Hash, PartialOrd, Ord, IntoStaticStr, EnumString)]
#[strum(serialize_all = "UPPERCASE", ascii_case_insensitive)]
pub enum RemuBreakPointRunMode {
    #[strum(serialize = "STOP")]
    #[strum(serialize = "STOPPER")]
    #[strum(to_string = "STOP")]
    Stop,
    #[strum(serialize = "WATCH")]
    #[strum(serialize = "WATCHER")]
    #[strum(to_string = "WATCH")]
    Watch
}

#[derive(Debug, PartialEq, Clone)]
pub struct AdvancedRemuBreakPoint {
    pub brk_type: RemuBreakPointType,
    pub access_mode: RemuBreakPointAccessMode,
    pub run_mode: RemuBreakPointRunMode,
    pub addr: u16,
    pub mask: u16,
    pub size: u16,
    pub value: u8,
    pub val_mask: u8,
    pub condition: Option<String127>,
    pub name: Option<String127>,
    pub step: Option<u16>
}

impl Default for AdvancedRemuBreakPoint {
    fn default() -> Self {
        Self {
            brk_type: RemuBreakPointType::Exec,
            access_mode: RemuBreakPointAccessMode::ReadWrite,
            run_mode: RemuBreakPointRunMode::Stop,
            addr: 0,
            mask: 0xFFFF,
            size: 1,
            value: 0,
            val_mask: 0,
            condition: None,
            name: None,
            step: None
        }
    }
}

impl Display for AdvancedRemuBreakPoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let brk = self;
        write!(
            f,
            "{},{},{},addr={},mask={},size={},value={},valmask={},name={},condition={},step={}",
            <&RemuBreakPointType as Into<&'static str>>::into(&brk.brk_type),
            <&RemuBreakPointAccessMode as Into<&'static str>>::into(&brk.access_mode),
            <&RemuBreakPointRunMode as Into<&'static str>>::into(&brk.run_mode),
            brk.addr,
            brk.mask,
            brk.size,
            brk.value,
            brk.val_mask,
            brk.name
                .as_ref()
                .map(|s| format!("\"{}\"", s.as_ref()))
                .unwrap_or("imported".to_owned()),
            brk.condition
                .as_ref()
                .map(|s| format!("\"{}\"", s.as_ref()))
                .unwrap_or("".to_owned()),
            brk.step
                .as_ref()
                .map(|s| format!("{s}"))
                .unwrap_or("".to_owned()),
        )
    }
}

impl std::str::FromStr for AdvancedRemuBreakPoint {
    type Err = String;

    /// The description of a REMU `acebreak` entry, as basm and rasm write it:
    /// `MEM,W,STOP,addr=49152,mask=65535,size=1,value=0,valmask=0,name="imported",condition=,step=`.
    /// Positional fields and `key=value` ones may come in any order; missing
    /// ones take their defaults (EXEC, RW, STOP, mask 0xFFFF, size 1). Numbers
    /// are decimal, or hexadecimal with `0x`, `#`, `&` or `$`. A name or a
    /// condition may be quoted, `"` (basm) or `'` (rasm), and then hold commas;
    /// `name=imported` (what [`Display`] writes for none) is no name, an empty
    /// condition or step none.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut brk = Self::default();
        for field in split_fields(text) {
            let field = field.trim();
            if field.is_empty() {
                continue;
            }
            let Some((key, value)) = field.split_once('=')
            else {
                if let Ok(kind) = RemuBreakPointType::from_str(field) {
                    brk.brk_type = kind;
                }
                else if let Ok(access) = RemuBreakPointAccessMode::from_str(field) {
                    brk.access_mode = access;
                }
                else if let Ok(run) = RemuBreakPointRunMode::from_str(field) {
                    brk.run_mode = run;
                }
                else {
                    return Err(format!("unknown breakpoint field {field:?}"));
                }
                continue;
            };
            let value = value.trim();
            let number = |max: u32| -> Result<u32, String> {
                parse_number(value)
                    .filter(|v| *v <= max)
                    .ok_or_else(|| format!("{key}={value}: expected a number up to {max}"))
            };
            let text127 = |text: &str| {
                String127::try_new(text.to_owned())
                    .map_err(|_| format!("{key}: longer than 127 characters"))
            };
            match key.trim().to_ascii_lowercase().as_str() {
                "addr" | "address" => brk.addr = number(0xFFFF)? as u16,
                "mask" => brk.mask = number(0xFFFF)? as u16,
                // the whole memory is 0x10000 bytes: as much as a u16 holds
                "size" => brk.size = number(0x10000)?.clamp(1, 0xFFFF) as u16,
                "value" => brk.value = number(0xFF)? as u8,
                "valmask" | "value_mask" => brk.val_mask = number(0xFF)? as u8,
                "name" => {
                    let name = unquoted(value);
                    brk.name = if name.is_empty() || name == "imported" {
                        None
                    }
                    else {
                        Some(text127(name)?)
                    };
                },
                "condition" => {
                    let condition = unquoted(value);
                    brk.condition = if condition.is_empty() {
                        None
                    }
                    else {
                        Some(text127(condition)?)
                    };
                },
                "step" => {
                    brk.step = if value.is_empty() {
                        None
                    }
                    else {
                        Some(number(0xFFFF)? as u16)
                    };
                },
                other => return Err(format!("unknown breakpoint field {other:?}"))
            }
        }
        Ok(brk)
    }
}

/// Split on commas outside quotes (names and conditions can hold commas):
/// basm writes `name="..."`, rasm the directive's own `NAME='...'`.
fn split_fields(text: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut quote: Option<char> = None;
    for c in text.chars() {
        match (quote, c) {
            (None, '"' | '\'') => {
                quote = Some(c);
                fields.last_mut().unwrap().push(c);
            },
            (Some(open), _) if c == open => {
                quote = None;
                fields.last_mut().unwrap().push(c);
            },
            (None, ',') => fields.push(String::new()),
            _ => fields.last_mut().unwrap().push(c)
        }
    }
    fields
}

/// A name or a condition without the quotes around it, `"` or `'`.
fn unquoted(value: &str) -> &str {
    let value = value.trim();
    for quote in ['"', '\''] {
        if let Some(inner) = value.strip_prefix(quote).and_then(|v| v.strip_suffix(quote)) {
            return inner;
        }
    }
    value
}

/// Decimal, or hexadecimal with `0x`, `#`, `&` or `$`.
fn parse_number(text: &str) -> Option<u32> {
    let text = text.trim();
    let hex = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .or_else(|| text.strip_prefix('#'))
        .or_else(|| text.strip_prefix('&'))
        .or_else(|| text.strip_prefix('$'));
    match hex {
        Some(digits) => u32::from_str_radix(digits, 16).ok(),
        None => text.parse().ok()
    }
}

pub enum RemuBreakPoint {
    Memory(u16, u8),
    Rom(u16, u8),
    Advanced(AdvancedRemuBreakPoint)
}

impl From<AdvancedRemuBreakPoint> for RemuBreakPoint {
    fn from(value: AdvancedRemuBreakPoint) -> Self {
        RemuBreakPoint::Advanced(value)
    }
}

pub enum RemuEntry {
    BreakPoint(RemuBreakPoint),
    // (name, address, bank)
    Label(String, u16, u8),
    // (name, value)
    Alias(String, u16)
}

impl From<RemuBreakPoint> for RemuEntry {
    fn from(value: RemuBreakPoint) -> Self {
        Self::BreakPoint(value)
    }
}

impl From<AdvancedRemuBreakPoint> for RemuEntry {
    fn from(value: AdvancedRemuBreakPoint) -> Self {
        Self::BreakPoint(value.into())
    }
}

impl Display for RemuEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RemuEntry::BreakPoint(brk) => {
                match brk {
                    RemuBreakPoint::Memory(address, bank) => {
                        write!(f, "brk {address} {bank};")
                    },
                    RemuBreakPoint::Rom(address, bank) => {
                        write!(f, "rombrk {address} {bank};")
                    },
                    RemuBreakPoint::Advanced(brk) => {
                        write!(f, "acebreak {brk};")
                    }
                }
            },
            RemuEntry::Label(name, address, bank) => write!(f, "label {name} {address} {bank};"),
            RemuEntry::Alias(name, value) => write!(f, "alias {name} {value};")
        }
    }
}

impl RemuEntry {
    pub fn new_breakpoint(address: u16, bank: u8) -> Self {
        Self::BreakPoint(RemuBreakPoint::Memory(address, bank))
    }

    pub fn new_rom_breakpoint(address: u16, bank: u8) -> Self {
        Self::BreakPoint(RemuBreakPoint::Rom(address, bank))
    }

    pub fn new_remu_breakpoint(brk: AdvancedRemuBreakPoint) -> Self {
        Self::BreakPoint(RemuBreakPoint::Advanced(brk))
    }

    pub fn new_label(name: String, address: u16, bank: u8) -> Self {
        Self::Label(name, address, bank)
    }

    pub fn new_alias(name: String, value: u16) -> Self {
        Self::Alias(name, value)
    }
}

#[derive(Clone, Debug)]
pub struct RemuChunk {
    riff: RiffChunk
}

impl Deref for RemuChunk {
    type Target = RiffChunk;

    fn deref(&self) -> &Self::Target {
        &self.riff
    }
}

impl From<RiffChunk> for RemuChunk {
    fn from(value: RiffChunk) -> Self {
        Self { riff: value }
    }
}

impl RemuChunk {
    const CODE: RiffCode = RiffCode::new(*b"REMU");

    delegate! {
        to self.riff {
            pub fn code(&self) -> &RiffCode;
            pub fn len(&self) -> &RiffLen;
            pub fn data(&self) -> &[u8];
            fn add_bytes(&mut self, data: &[u8]);
        }
    }

    pub fn empty() -> Self {
        Self::from(Self::CODE, Default::default())
    }

    pub fn from<C: Into<RiffCode>>(code: C, content: Vec<u8>) -> Self {
        let code = code.into();
        assert_eq!(code, Self::CODE);

        Self {
            riff: RiffChunk::new(code, content)
        }
    }

    pub fn add_entry(&mut self, entry: &RemuEntry) {
        self.add_bytes(entry.to_string().as_bytes());
    }
}

#[cfg(test)]
mod test {
    use std::str::FromStr;

    use super::*;

    #[test]
    fn test_string_enum() {
        let repr: &'static str = RemuBreakPointAccessMode::ReadWrite.into();
        assert_eq!("RW", repr);

        let repr: &'static str = RemuBreakPointAccessMode::Write.into();
        assert_eq!("WRITE", repr);

        assert_eq!(
            RemuBreakPointAccessMode::from_str("R").unwrap(),
            RemuBreakPointAccessMode::Read
        );

        assert_eq!(
            RemuBreakPointAccessMode::from_str("r").unwrap(),
            RemuBreakPointAccessMode::Read
        );

        assert_eq!(
            RemuBreakPointAccessMode::from_str("WRITE").unwrap(),
            RemuBreakPointAccessMode::Write
        );

        assert_eq!(
            RemuBreakPointAccessMode::from_str("WRite").unwrap(),
            RemuBreakPointAccessMode::Write
        );
    }

    #[test]
    fn a_description_is_read_back() {
        let written = AdvancedRemuBreakPoint {
            brk_type: RemuBreakPointType::Mem,
            access_mode: RemuBreakPointAccessMode::Write,
            run_mode: RemuBreakPointRunMode::Watch,
            addr: 0xC000,
            mask: 0xFFFF,
            size: 16,
            value: 0x80,
            val_mask: 0x80,
            condition: Some(String127::try_new("A==2,B==3".to_owned()).unwrap()),
            name: Some(String127::try_new("screen, top".to_owned()).unwrap()),
            step: Some(3)
        };
        assert_eq!(written.to_string().parse::<AdvancedRemuBreakPoint>().unwrap(), written);
        let plain = AdvancedRemuBreakPoint::default();
        assert_eq!(plain.to_string().parse::<AdvancedRemuBreakPoint>().unwrap(), plain);
    }

    #[test]
    fn rasm_quotes_any_order_and_defaults() {
        let rasm = "IO,addr=#7F00,mask=&C000,W,NAME='ink, set',CONDITION='A=5'"
            .parse::<AdvancedRemuBreakPoint>()
            .unwrap();
        assert_eq!(rasm.brk_type, RemuBreakPointType::IO);
        assert_eq!(rasm.access_mode, RemuBreakPointAccessMode::Write);
        assert_eq!(rasm.run_mode, RemuBreakPointRunMode::Stop);
        assert_eq!((rasm.addr, rasm.mask, rasm.size), (0x7F00, 0xC000, 1));
        assert_eq!(rasm.name.as_ref().map(|n| n.as_ref().to_owned()), Some("ink, set".to_owned()));
        assert_eq!(rasm.condition.as_ref().map(|c| c.as_ref().to_owned()), Some("A=5".to_owned()));
        assert_eq!(rasm.step, None);

        let bare = "exec,addr=$4000,name=imported,condition=,step=0".parse::<AdvancedRemuBreakPoint>().unwrap();
        assert_eq!((bare.addr, bare.name, bare.condition, bare.step), (0x4000, None, None, Some(0)));
        assert_eq!("MEM,size=65536".parse::<AdvancedRemuBreakPoint>().unwrap().size, 0xFFFF);
    }

    #[test]
    fn what_is_refused() {
        assert!("BOGUS".parse::<AdvancedRemuBreakPoint>().is_err());
        assert!("EXEC,addr=0x10000".parse::<AdvancedRemuBreakPoint>().is_err());
        assert!("EXEC,value=256".parse::<AdvancedRemuBreakPoint>().is_err());
        assert!("EXEC,colour=1".parse::<AdvancedRemuBreakPoint>().is_err());
        let long = format!("EXEC,name=\"{}\"", "x".repeat(128));
        assert!(long.parse::<AdvancedRemuBreakPoint>().is_err());
    }
}

