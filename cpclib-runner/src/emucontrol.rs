use std::collections::HashSet;
use std::fmt::Display;
use std::io::Read;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::str::FromStr;
use std::time::Duration;

use clap::{ArgAction, Command, CommandFactory, Parser, Subcommand, ValueEnum, value_parser};
use cpclib_common::camino::{Utf8Path, Utf8PathBuf};
use cpclib_common::itertools::Itertools;
use cpclib_common::parse_value;
use cpclib_csl::ResetType;
use delegate;
use enigo::{Enigo, Key, Keyboard, Mouse, Settings};
#[cfg(windows)]
use fs_extra;
use ini::Ini;
#[cfg(feature = "screenshot")]
use xcap::image::{ImageBuffer, Rgba, open};

use crate::ace_config::{AceConfig, AceConfigFlag};
use crate::delegated::{DelegatedRunner, clear_base_cache_folder};
use crate::embedded::EmbeddedRoms;
use crate::event::EventObserver;
use crate::runner::Runner;
use crate::runner::emulator::Emulator;
#[cfg(feature = "screenshot")]
use crate::runner::emulator::ace_api;
#[cfg(feature = "screenshot")]
use crate::runner::emulator::amspiritlite_api;
#[cfg(feature = "screenshot")]
use crate::runner::emulator::js1984_robot_api;
#[cfg(all(feature = "screenshot", unix))]
use crate::runner::emulator::native1984_monitor;
#[cfg(feature = "screenshot")]
use crate::runner::emulator::sugarbox_api;
use crate::runner::exec::RunnerWithClap;

#[cfg(feature = "screenshot")]
type Screenshot = ImageBuffer<Rgba<u8>, Vec<u8>>;

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq, Hash)]
pub enum AmstradRom {
    Orgams,
    Unidos
}

/// The (embedded resource name, upper ROM slot) pairs needed to fully
/// provision `rom` - shared across every emulator with its own per-slot
/// ROM loading (native 1984's `--rom-slot=`, CPCEC's profile `highXX=`,
/// WinAPE's `[ROMS] Upper(N)=`). Orgams needs all four of its own ROMs
/// present together (confirmed live: a lone `ORGAMS.ROM` boots and its RSX
/// is recognized, but refuses to start - "Missing ROMs" - until
/// `ORGEXT`/`MONOGAMS`/`BRICBRAC` are there too). Every slot kept within
/// 1-15, satisfying Orgams' own tightest documented constraint
/// (`BRICBRAC.ROM` needs 1-15 specifically for its `|BURN` RSX) even
/// though `ORGEXT`/`MONOGAMS` would each tolerate up to 127.
///
/// Unidos at slot 6, not 7: confirmed live, the hard way, that slot 7 is
/// where every one of these emulators already defaults its own AMSDOS-
/// compatible disc ROM to (native 1984's built-in AMSDOS; WinAPE's own
/// real config already had `Upper(7)=ParaDOS 1-2+`) - and Unidos' own
/// documentation says outright it does not talk to floppy drives itself,
/// it *chains onto* AMSDOS/ParaDOS for that. Slot 7 first (matching Ace's
/// own table below) silently evicted that companion ROM instead of
/// layering on top of it: Unidos still booted (`UniDOS (standalone)`) but
/// `cat`/`load"dfa:` answered "Bad command"/"Device ???: [ROOT]" - no
/// disc access at all, nothing to do with Albireo. Moving Unidos to slot
/// 6 leaves slot 7's own AMSDOS/ParaDOS in place: the exact same session
/// then booted `UniDOS (integrated)` and `cat` listed the disc's real
/// files.
fn amstrad_rom_slot_files(rom: AmstradRom) -> &'static [(&'static str, u8)] {
    match rom {
        AmstradRom::Orgams => {
            &[
                ("BRICBRAC.ROM", 12),
                ("MONOGAMS.ROM", 13),
                ("ORGEXT.ROM", 14),
                ("ORGAMS.ROM", 15)
            ]
        },
        AmstradRom::Unidos => &[("unidos.rom", 6)]
    }
}

/// Writes the embedded ROM resource `roms://{embedded_name}` to `dst` if
/// it is not already there - shared by every emulator's own ROM
/// provisioning below, so the "only write if missing" idempotency (don't
/// re-write a large binary on every single launch) lives in one place.
fn ensure_embedded_rom_written(dst: &Utf8Path, embedded_name: &str) -> Result<(), String> {
    if dst.exists() {
        return Ok(());
    }
    let src = format!("roms://{embedded_name}");
    let data = EmbeddedRoms::get(&src).unwrap_or_else(|| panic!("{src} not embedded"));
    // the emulator may not have been installed yet: its ROM folder is not there
    if let Some(folder) = dst.parent() {
        fs_err::create_dir_all(folder).map_err(|e| format!("cannot create {folder}: {e}"))?;
    }
    fs_err::write(dst, data.data).map_err(|e| format!("cannot write {dst}: {e}"))
}

#[derive(Debug, Default, Clone, Copy)]
#[repr(u8)]
pub enum Crtc {
    #[default]
    Zero = 0,
    One,
    Two,
    Three,
    Four
}

impl Display for Crtc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let val = *self as u8;
        write!(f, "{val}")
    }
}

impl TryFrom<u8> for Crtc {
    type Error = String;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Crtc::Zero),
            1 => Ok(Crtc::One),
            2 => Ok(Crtc::Two),
            3 => Ok(Crtc::Three),
            4 => Ok(Crtc::Four),

            val => Err(format!("{val} is not a valid CRTC value"))
        }
    }
}

impl FromStr for Crtc {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "0" | "zero" => Ok(Crtc::Zero),
            "1" | "one" => Ok(Crtc::One),
            "2" | "two" => Ok(Crtc::Two),
            "3" | "three" => Ok(Crtc::Three),
            "4" | "four" => Ok(Crtc::Four),

            val => Err(format!("{val} is not a valid CRTC value"))
        }
    }
}

impl Crtc {
    /// Convert to CSL CrtcModel
    pub fn to_csl_model(self) -> cpclib_csl::CrtcModel {
        match self {
            Crtc::Zero => cpclib_csl::CrtcModel::Type0,
            Crtc::One => cpclib_csl::CrtcModel::Type1,
            Crtc::Two => cpclib_csl::CrtcModel::Type2,
            Crtc::Three => cpclib_csl::CrtcModel::Type3,
            Crtc::Four => cpclib_csl::CrtcModel::Type4
        }
    }
}

/// Convert memory size (in KB) to CSL MemoryExpansion
fn memory_to_csl_expansion(memory: u32) -> cpclib_csl::MemoryExpansion {
    match memory {
        128 => cpclib_csl::MemoryExpansion::Kb128,
        256 => cpclib_csl::MemoryExpansion::Kb256Standard,
        512 => cpclib_csl::MemoryExpansion::Kb512DkTronics,
        4096 => cpclib_csl::MemoryExpansion::Mb4,
        _ => cpclib_csl::MemoryExpansion::Kb128 // default
    }
}

#[cfg(feature = "screenshot")]
type EmuScreenShot = ImageBuffer<Rgba<u8>, Vec<u8>>;

#[derive(Debug)]
pub enum EmuWindow {
    #[cfg(feature = "screenshot")]
    Xcap(xcap::Window),
    Xvfb(usize, Option<wmctrl::Window>)
}

impl EmuWindow {
    /// macOS: a window behind the others can be a thumbnail (Stage Manager shows them so at the
    /// side of the screen) and does not get the keys: its process comes to the front.
    /// Elsewhere, nothing.
    #[cfg(feature = "screenshot")]
    pub fn bring_to_front(&self) {
        #[cfg(target_os = "macos")]
        if let EmuWindow::Xcap(window) = self
            && let Ok(pid) = window.pid()
        {
            let brought = std::process::Command::new("osascript")
                .arg("-e")
                .arg(format!(
                    "tell application \"System Events\" to set frontmost of \
                     (first process whose unix id is {pid}) to true"
                ))
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if brought {
                std::thread::sleep(Duration::from_millis(1500));
            }
        }
    }

    #[cfg(feature = "screenshot")]
    pub fn capture_image(&self) -> EmuScreenShot {
        match self {
            #[cfg(feature = "screenshot")]
            EmuWindow::Xcap(window) => {
                self.bring_to_front();
                window.capture_image().unwrap()
            },
            EmuWindow::Xvfb(_display, window) => {
                match window {
                    Some(window) => {
                        let _cmd = std::process::Command::new("xwd")
                            .args(["-name", window.title(), "-out", "/tmp/screen.xwd"])
                            .output()
                            .unwrap();

                        unimplemented!()
                    },

                    None => {
                        let _cmd = std::process::Command::new("xwd")
                            .args(["-out", "/tmp/screen.xwd"])
                            .output()
                            .unwrap();

                        unimplemented!()
                    }
                }
            },
        }
    }
}

pub(crate) enum WindowEventsManager {
    Enigo(Enigo)
}

impl From<Enigo> for WindowEventsManager {
    fn from(value: Enigo) -> Self {
        Self::Enigo(value)
    }
}

#[derive(Clone, Debug, Copy)]
pub enum HostKey {
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    Ascii(char),
    Return
}

impl HostKey {
    pub fn enigo(&self) -> (Option<enigo::Key>, enigo::Key) {
        match self {
            Self::F1 => (None, Key::F1),
            Self::F2 => (None, Key::F2),
            Self::F3 => (None, Key::F3),
            Self::F4 => (None, Key::F4),
            Self::F5 => (None, Key::F5),
            Self::F6 => (None, Key::F6),
            Self::F7 => (None, Key::F7),
            Self::F8 => (None, Key::F8),
            Self::F9 => (None, Key::F9),
            Self::F10 => (None, Key::F10),
            Self::F11 => (None, Key::F11),
            Self::F12 => (None, Key::F12),
            Self::Ascii(c) => {
                // handle boring French keyboard ?
                if *c == '1' {
                    (Some(Key::Shift), Key::Unicode('&'))
                }
                else if *c == '2' {
                    (Some(Key::Shift), Key::Unicode('é'))
                }
                else if *c == '3' {
                    (Some(Key::Shift), Key::Unicode('"'))
                }
                else if *c == '4' {
                    (Some(Key::Shift), Key::Unicode('\''))
                }
                else if *c == '5' {
                    (Some(Key::Shift), Key::Unicode('('))
                }
                else if *c == '6' {
                    (Some(Key::Shift), Key::Unicode('-'))
                }
                else if *c == '7' {
                    (Some(Key::Shift), Key::Unicode('è'))
                }
                else if *c == '8' {
                    (Some(Key::Shift), Key::Unicode('_'))
                }
                else if *c == '9' {
                    (Some(Key::Shift), Key::Unicode('ç'))
                }
                else if *c == '0' {
                    (Some(Key::Shift), Key::Unicode('à'))
                }
                else if *c == '?' {
                    (Some(Key::Shift), Key::Unicode(','))
                }
                else if *c == '.' {
                    (Some(Key::Shift), Key::Unicode(';'))
                }
                else if *c == '/' {
                    (Some(Key::Shift), Key::Unicode(':'))
                }
                else if *c == '§' {
                    (Some(Key::Shift), Key::Unicode('!'))
                }
                else if *c == '%' {
                    (Some(Key::Shift), Key::Unicode('ù'))
                }
                else if *c == '£' {
                    (Some(Key::Shift), Key::Unicode('$'))
                }
                else if *c == '+' {
                    (Some(Key::Shift), Key::Unicode('='))
                }
                else if c.is_ascii_uppercase() {
                    (Some(Key::Shift), Key::Unicode(c.to_ascii_lowercase()))
                }
                else {
                    (None, Key::Unicode(*c))
                }
            },
            Self::Return => (None, Key::Return)
        }
    }
}

impl HostKey {
    pub fn char(&self) -> Option<char> {
        match self {
            Self::Ascii(c) => Some(*c),
            _ => None
        }
    }
}

#[derive(Clone, Debug)]
pub struct HostKeys(Vec<HostKey>);

impl From<char> for HostKey {
    fn from(value: char) -> Self {
        if value == '\n' {
            HostKey::Return
        }
        else {
            HostKey::Ascii(value)
        }
    }
}

impl Deref for HostKeys {
    type Target = Vec<HostKey>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<&str> for HostKeys {
    fn from(value: &str) -> Self {
        Self(value.chars().map(|c| c.into()).collect_vec())
    }
}

/// The place of a character on a CPC keyboard, as the macOS virtual key code of the key at the
/// same place on a US keyboard, and whether Shift is held.
#[cfg(target_os = "macos")]
fn cpc_key_place(c: char) -> Option<(bool, u32)> {
    const LETTERS: [u32; 26] = [
        0x00, 0x0B, 0x08, 0x02, 0x0E, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2E, 0x2D, 0x1F,
        0x23, 0x0C, 0x0F, 0x01, 0x11, 0x20, 0x09, 0x0D, 0x07, 0x10, 0x06
    ];
    const DIGITS: [u32; 10] = [0x1D, 0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19];
    // the CPC's shifted digits: ! " # $ % & ' ( ) and _ on 0
    const SHIFTED_DIGITS: &str = "_!\"#$%&'()";
    Some(match c {
        'a'..='z' => (false, LETTERS[c as usize - 'a' as usize]),
        'A'..='Z' => (true, LETTERS[c as usize - 'A' as usize]),
        '0'..='9' => (false, DIGITS[c as usize - '0' as usize]),
        '\n' => (false, 0x24),
        ' ' => (false, 0x31),
        '.' => (false, 0x2F),
        ',' => (false, 0x2B),
        _ => {
            let digit = SHIFTED_DIGITS.find(c)?;
            (true, DIGITS[digit])
        }
    })
}

impl WindowEventsManager {
    pub fn wait_a_bit() {
        std::thread::sleep(Duration::from_millis(1000 / 20));
    }

    pub fn alt_key<K: Into<HostKey>>(&mut self, key: K) {
        let key = key.into();
        match self {
            Self::Enigo(_enigo) => {
                self.enigo_press_with_extra(Key::Alt, key);
            }
        }
    }

    // TODO check why it is not written as the ALT version
    pub fn ctrl_char<K: Into<HostKey>>(&mut self, c: K) {
        let c = c.into();
        match self {
            Self::Enigo(_enigo) => {
                self.enigo_press_with_extra(Key::Control, c);
            }
        }
    }

    fn enigo_press_with_extra<K: Into<HostKey>>(&mut self, extra: Key, c: K) {
        let c = c.into();

        match self {
            Self::Enigo(enigo) => {
                let (extra2, c) = c.enigo();
                if let Some(extra2) = extra2
                    && extra2 != extra
                {
                    // Left as eprintln!: `WindowEventsManager`/`RobotImpl` have
                    // no `EventObserver` in scope, and this low-level keystroke
                    // helper is reached from many Robot methods (`close`,
                    // `unidos_select_drive`, `type_text`, ...) that don't carry
                    // one either - threading it through would touch the whole
                    // keystroke-simulation surface for one rare diagnostic.
                    eprintln!("{c:?} requires a different modifier than {extra:?}");
                }

                enigo.key(extra, enigo::Direction::Press).unwrap();
                Self::wait_a_bit();
                enigo.key(c, enigo::Direction::Press).unwrap();
                Self::wait_a_bit();
                enigo.key(c, enigo::Direction::Release).unwrap();
                Self::wait_a_bit();
                enigo.key(extra, enigo::Direction::Release).unwrap();
                Self::wait_a_bit();
            }
        }
    }

    pub fn type_text<T: Into<HostKeys>>(&mut self, txt: T) {
        let txt = txt.into();
        match self {
            Self::Enigo(_enigo) => {
                // asking enigo to write the full char does not work at all
                for k in txt.iter() {
                    self.type_key(*k)
                }
            }
        }
    }

    /// Types s by the keys' places on a CPC keyboard, not by the characters: for an emulator that
    /// reads where a key is (Cadence), whatever the host's layout. On a French host, `"` is the
    /// unshifted 3 key, so typing the character gives a 3 on the CPC; here `"` is Shift + the
    /// key of 2, as on the CPC. macOS only (its virtual key codes are places); elsewhere the
    /// characters are typed.
    pub fn type_text_by_place(&mut self, s: &str) {
        #[cfg(target_os = "macos")]
        {
            let Self::Enigo(enigo) = self;
            for c in s.chars() {
                let Some((shift, code)) = cpc_key_place(c)
                else {
                    eprintln!("{c:?} has no place on the CPC keyboard here: not typed");
                    continue;
                };
                if shift {
                    enigo.key(Key::Shift, enigo::Direction::Press).unwrap();
                    Self::wait_a_bit();
                }
                enigo.key(Key::Other(code), enigo::Direction::Press).unwrap();
                Self::wait_a_bit();
                enigo.key(Key::Other(code), enigo::Direction::Release).unwrap();
                Self::wait_a_bit();
                if shift {
                    enigo.key(Key::Shift, enigo::Direction::Release).unwrap();
                    Self::wait_a_bit();
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        self.type_text(s);
    }

    pub fn type_char(&mut self, c: char) {
        match self {
            Self::Enigo(_enigo) => self.type_key(c)
        }
    }

    pub fn type_key<K: Into<HostKey>>(&mut self, k: K) {
        let k = k.into();
        match self {
            Self::Enigo(_) => {
                let (meta, key) = k.enigo();
                if let Some(meta) = meta {
                    self.enigo_press_with_extra(meta, k);
                }
                else {
                    self.enigo_click_key(key);
                }
            }
        }
    }

    pub fn r#return(&mut self) {
        self.type_char('\n')
    }

    fn enigo_click_key(&mut self, key: Key) {
        match self {
            // TODO really do this way ? This is more complex than expected
            Self::Enigo(enigo) => {
                // enigo.key(key, Direction::Click).unwrap(); // this does not work :(

                enigo.key(key, enigo::Direction::Press).unwrap();
                Self::wait_a_bit();
                enigo.key(key, enigo::Direction::Release).unwrap();
                Self::wait_a_bit();
            }
        }
    }

    // #[cfg(windows)]
    // fn click_key(&mut self, key: Key) {
    // dbg!(&key);
    //
    // #[cfg(windows)]
    // match key {
    // https://boostrobotics.eu/windows-key-codes/
    // Key::Unicode(v) if v.is_ascii_digit() => {
    // if false {
    // let nb = v as u32 - '0' as u32;
    //
    // self.enigo
    // .key(Key::RShift, enigo::Direction::Press)
    // .unwrap();
    // Self::wait_a_bit();
    // Self::wait_a_bit();
    //
    // let lut = ['à', '&', 'é', '"', '\'', '(', '-', 'è', '_', 'ç'][nb as usize];
    // dbg!(nb, lut);
    // let key = Key::Unicode(lut);
    //
    // self.enigo.key(key, enigo::Direction::Press).unwrap();
    // Self::wait_a_bit();
    // Self::wait_a_bit();
    // self.enigo.key(key, enigo::Direction::Release).unwrap();
    //
    // self.enigo
    // .key(Key::RShift, enigo::Direction::Release)
    // .unwrap();
    // Self::wait_a_bit();
    // }
    //
    // self.enigo.text(dbg!(&format!("{v}"))).unwrap();
    // },
    // _ => {
    // dbg!(key);
    // self.enigo.key(key, enigo::Direction::Press).unwrap();
    // Self::wait_a_bit();
    // self.enigo.key(key, enigo::Direction::Release).unwrap();
    // Self::wait_a_bit();
    // }
    // };
    // }
}

/// It seems ACE-DL is not able to read several rasm debug file. Only the latest one is taken into account.
/// So here we merge them
pub fn merge_rasm_debug<P: AsRef<Utf8Path>>(from: &[P]) -> std::io::Result<String> {
    // collect all of them
    let mut content = String::new();
    for (i, fname) in from.iter().enumerate() {
        fs_err::File::open(fname.as_ref())?.read_to_string(&mut content)?;
        if i != from.len() - 1 && !content.ends_with(';') {
            content.push(';')
        }
    }

    // filter duplicates
    // TODO no semantic of the file is used so it will fail with the presence of any ';'
    let mut content = content.split(';').sorted().unique().join(";");
    content.push(';');

    Ok(content)
}

/// Marge all .rasm files in a temporary file
pub fn merge_rasm_debug_to_tmp<P: AsRef<Utf8Path>>(from: &[P]) -> std::io::Result<Utf8PathBuf> {
    let content = merge_rasm_debug(from)?;

    let tempfile = camino_tempfile::Builder::new()
        .suffix("_merged.rasm")
        .tempfile()
        .unwrap();
    let path = tempfile.into_temp_path();
    let path = path.keep().unwrap();
    fs_err::write(&path, content)?;

    Ok(path)
}

/// Read a rasm debug file and convert it in winape sym string
pub fn rasm_debug_to_winape_sym(src: &Utf8Path) -> std::io::Result<String> {
    let content = fs_err::read_to_string(src)?;
    Ok(content
        .split(";")
        .filter(|code| code.starts_with("label") | code.starts_with("alias"))
        .map(|code| {
            let mut spliter = code.split_ascii_whitespace();
            spliter.next(); // consume alias or label

            let label = spliter.next().unwrap().replace('.', "_");
            let value = spliter.next().unwrap();
            let value = &mut value.as_bytes();
            let value = parse_value::<_, ()>(value).unwrap();

            format!("{label} #{value:.X}")
        })
        .join("\n"))
}

#[derive(Debug, Clone, bon::Builder)]
pub struct EmulatorConf {
    pub drive_a: Option<Utf8PathBuf>,
    pub drive_b: Option<Utf8PathBuf>,
    pub snapshot: Option<Utf8PathBuf>,
    /// A CPC+ cartridge (.cpr): the emulated machine is then a Plus
    pub cartridge: Option<Utf8PathBuf>,

    #[builder(default)]
    pub roms_configuration: HashSet<AmstradRom>,

    #[builder(default)]
    pub debug_files: Vec<Utf8PathBuf>,
    pub break_on_bad_vbl: bool,
    pub break_on_bad_hbl: bool,

    /// The file name to launch automatically
    pub auto_run: Option<String>,

    /// The file that contains the command to automaticall type
    pub auto_type: Option<Utf8PathBuf>,

    pub memory: Option<u32>,

    pub crtc: Option<Crtc>,

    /// Do not display the window
    pub transparent: bool,

    /// The emulator is driven by a `Robot`, which needs its remote API (not every build of the
    /// emulator has it, so it must not be requested otherwise)
    #[builder(default)]
    pub robot_api: bool,

    /// An Albireo (a folder, or an image) plugged in the emulator, when it can do it by itself
    pub albireo: Option<Utf8PathBuf>
}

impl EmulatorConf {
    /// Convert HFE drive to DSK if needed for emulators that don't support HFE
    #[cfg(feature = "hfe")]
    fn convert_drive_if_needed(
        drive: &Option<Utf8PathBuf>,
        emu: &Emulator
    ) -> Result<Option<Utf8PathBuf>, String> {
        if let Some(drive_path) = drive {
            if drive_path
                .extension()
                .map(|ext| ext.eq_ignore_ascii_case("hfe"))
                .unwrap_or(false)
                && !emu.accept_hfe()
            {
                // Convert HFE to temporary DSK
                let tempfile = camino_tempfile::Builder::new()
                    .suffix(".dsk")
                    .tempfile()
                    .map_err(|e| format!("Failed to create temporary DSK file: {}", e))?;

                let dsk_path = tempfile.into_temp_path();

                // Keep the temporary file and get the path as Utf8PathBuf
                let dsk_path_utf8 = dsk_path
                    .keep()
                    .map_err(|e| format!("Failed to keep temporary DSK file: {}", e))?;

                cpclib_disc::convert_hfe_to_dsk(drive_path, &dsk_path_utf8)?;

                Ok(Some(dsk_path_utf8))
            }
            else {
                Ok(Some(drive_path.clone()))
            }
        }
        else {
            Ok(None)
        }
    }

    /// Check if drive uses HFE format when feature is not enabled
    #[cfg(not(feature = "hfe"))]
    fn check_hfe_not_supported(drive: &Option<Utf8PathBuf>) -> Result<Option<Utf8PathBuf>, String> {
        if let Some(drive_path) = drive {
            if drive_path
                .extension()
                .map(|ext| ext.eq_ignore_ascii_case("hfe"))
                .unwrap_or(false)
            {
                return Err(format!(
                    "HFE format is not supported. File '{}' requires the 'hfe' feature. \
                    Please rebuild with --features hfe or use a DSK file instead.",
                    drive_path
                ));
            }
            Ok(Some(drive_path.clone()))
        }
        else {
            Ok(None)
        }
    }

    /// Generate the args for the corresponding emulator
    pub fn args_for_emu(
        &self,
        emu: &Emulator,
        o: &dyn EventObserver
    ) -> Result<Vec<String>, String> {
        // Emulators that natively accept a CSL file get one synthesized
        // from this whole config, instead of per-field ad-hoc CLI args.
        if emu.accept_csl() {
            return self.args_for_emu_amspirit_with_csl(emu);
        }

        // Convert HFE to DSK if needed
        #[cfg(feature = "hfe")]
        let drive_a = Self::convert_drive_if_needed(&self.drive_a, emu)?;

        #[cfg(not(feature = "hfe"))]
        let drive_a = Self::check_hfe_not_supported(&self.drive_a)?;

        #[cfg(feature = "hfe")]
        let drive_b = Self::convert_drive_if_needed(&self.drive_b, emu)?;

        #[cfg(not(feature = "hfe"))]
        let drive_b = Self::check_hfe_not_supported(&self.drive_b)?;

        let mut args = Vec::default();

        // AMSpiriT Lite's screenshot() (below, on AmspiritUsedEmulator)
        // needs to know the exact port its HTTP debug server is listening
        // on - pin it explicitly rather than trusting whatever
        // `amspirit-lite.conf` the current user happens to have saved.
        #[cfg(feature = "screenshot")]
        if let Emulator::AmspiritLite(_) = emu {
            args.push("--web-port".to_owned());
            args.push(amspiritlite_robot_port().to_string());
        }

        // `AceUsedEmulator::read_memory`/`write_memory` (below) need ACE's
        // own web API listening on a fixed, known port - same reasoning as
        // AMSpiriT Lite above. Deliberately no `-borderless` here: unlike
        // the DAP backend's own ACE launch, this Robot-launched instance's
        // existing `screenshot()` override and Orgams keystroke automation
        // both depend on a real, normally-decorated window.
        #[cfg(feature = "screenshot")]
        if let Emulator::Ace(_) = emu
            && self.robot_api
        {
            args.push("-enable_webapi".to_owned());
            args.push("-web_port".to_owned());
            args.push(ACE_ROBOT_WEB_API_PORT.to_string());
        }

        // CPCSyntaxError: its command API (`--api=PORT`), which takes the screenshots
        #[cfg(feature = "screenshot")]
        if let Emulator::CpcSyntaxError(_) = emu
            && self.robot_api
        {
            args.push(format!("--api={CPCSE_ROBOT_API_PORT}"));
        }

        // bemu: a window unless transparent; its HTTP API when a Robot (or a headless run) needs it
        #[cfg(feature = "screenshot")]
        if let Emulator::Bemu(_) = emu {
            if !self.transparent {
                args.push("--window".to_owned());
            }
            if self.robot_api || self.transparent {
                args.push("--debug-server".to_owned());
                args.push("--debug-port".to_owned());
                args.push(BEMU_ROBOT_PORT.to_string());
            }
            if let Some(albireo) = &self.albireo {
                args.push("--albireo".to_owned());
                args.push(emu.launch_fname(albireo)?.to_string());
            }
        }

        // its configuration (where its ROMs are) is in the bundle's Resources: without it
        // konCePCja looks for them beside the executable and stops
        if let Emulator::Koncepcja(_) = emu
            && cfg!(target_os = "macos")
        {
            let exec = emu.configuration::<()>().exec_fname();
            if let Some(cfg) = exec
                .parent()
                .and_then(|d| d.parent())
                .map(|c| c.join("Resources").join("koncepcja.cfg"))
                .filter(|c| c.exists())
            {
                args.push(format!("--cfg_file={cfg}"));
            }
        }
        if let (Emulator::Koncepcja(_), Some(_)) = (emu, &self.cartridge) {
            args.push("--override=system.model=3".to_owned()); // the 6128+
        }

        if let Some(drive_a) = &drive_a {
            match emu {
                Emulator::Bemu(_) => {
                    args.push("--dsk".to_owned());
                    args.push(emu.launch_fname(drive_a)?.to_string());
                },
                Emulator::CpcEmu(_) => args.push(cpcemu_fname(emu, drive_a)?),
                Emulator::Ace(_)
                | Emulator::Cpcec(_)
                | Emulator::RetroVm(_)
                | Emulator::Cadence(_) => args.push(drive_a.to_string()),
                // `amspirit-lite [OPTION...] [FILE]` - the medium is the
                // trailing positional argument, whatever kind it is.
                Emulator::AmspiritLite(_) => args.push(drive_a.to_string()),
                Emulator::SugarBoxV2(_) => args.push(drive_a.to_string()),
                Emulator::Winape(_) | Emulator::Amspirit(_) => {
                    args.push(emu.wine_compatible_fname(drive_a)?.to_string())
                },
                Emulator::CpcEmuPower(_cpc_emu_power_version) => {
                    args.push(format!("--dsk0={}", emu.wine_compatible_fname(drive_a)?))
                },
                Emulator::CapriceForever(_) => {
                    args.push(format!("/DriveA={}", emu.wine_compatible_fname(drive_a)?))
                },
                Emulator::Emulator1984(_) => {
                    args.push(format!("--disk-a={drive_a}"));
                },
                Emulator::CpcSyntaxError(_) => {
                    args.push("--load".to_owned());
                    args.push(emu.launch_fname(drive_a)?.to_string());
                },
                // `koncepcja [options] <slotfile(s)>`: the first .dsk goes in
                // drive A, the second one in drive B.
                Emulator::Koncepcja(_) => args.push(emu.launch_fname(drive_a)?.to_string()),
                // `tuxape [options] [disc]`: the positional argument is the disc of drive A.
                Emulator::TuxApe(_) => args.push(emu.launch_fname(drive_a)?.to_string()),
                // `DrawnCPC [file]`: its only argument, a disc or a tape
                Emulator::DrawnCpc(_) => args.push(emu.launch_fname(drive_a)?.to_string())
            }
        }

        if let Some(drive_b) = &drive_b {
            match emu {
                Emulator::Bemu(_) => {
                    args.push("--dsk-b".to_owned());
                    args.push(emu.launch_fname(drive_b)?.to_string());
                },
                Emulator::Ace(_) => return Err("Drive B not yet handled".to_owned()),
                Emulator::CpcEmu(_) => return Err("Drive B not yet handled".to_owned()),
                Emulator::Cpcec(_) => return Err("Drive B not yet handled".to_owned()),
                Emulator::Winape(_) => return Err("Drive B not yet handled".to_owned()),
                Emulator::Amspirit(_) => return Err("Drive B not yet handled".to_owned()),
                Emulator::AmspiritLite(_) => return Err("Drive B not yet handled".to_owned()),
                Emulator::SugarBoxV2(_) => return Err("Drive B not yet handled".to_owned()),
                Emulator::CpcEmuPower(_cpc_emu_power_version) => {
                    args.push(format!("--dsk1={}", emu.wine_compatible_fname(drive_b)?))
                },
                Emulator::CapriceForever(_) => args.push(format!("/DriveB={drive_b}")),
                Emulator::RetroVm(_) => return Err("Drive B not yet handled".to_owned()),
                Emulator::Cadence(_) => return Err("Drive B not yet handled".to_owned()),
                Emulator::Emulator1984(_) => args.push(format!("--disk-b={drive_b}")),
                Emulator::CpcSyntaxError(_) => return Err("Drive B not yet handled".to_owned()),
                Emulator::Koncepcja(_) => {
                    if drive_a.is_none() {
                        return Err(
                            "konCePCja puts its first disc in drive A: drive B needs drive A"
                                .to_owned()
                        );
                    }
                    args.push(emu.launch_fname(drive_b)?.to_string())
                },
                // `--insert <drive>:<file>`
                Emulator::TuxApe(_) => {
                    args.push("--insert".to_owned());
                    args.push(format!("B:{}", emu.launch_fname(drive_b)?));
                },
                Emulator::DrawnCpc(_) => {
                    return Err("DrawnCPC takes one disc only, in drive A".to_owned());
                }
            }
        }

        if let Some(sna) = &self.snapshot {
            match emu {
                Emulator::Bemu(_) => {
                    args.push("--sna".to_owned());
                    args.push(emu.launch_fname(sna)?.to_string());
                },
                Emulator::Ace(_ace_version) => args.push(sna.to_string()),
                Emulator::CpcEmu(_) => args.push(cpcemu_fname(emu, sna)?),
                Emulator::Cpcec(_cpcec_version) => args.push(sna.to_string()),
                Emulator::SugarBoxV2(_) => args.push(sna.to_string()),
                Emulator::Winape(_winape_version) => {
                    let fname = emu.wine_compatible_fname(sna)?;
                    args.push(format!("/SN:{fname}"));
                },
                Emulator::Amspirit(_v) => {
                    let fname = emu.wine_compatible_fname(sna)?;
                    args.push(format!("--file={fname}"));
                },
                // Not `--file=`: the Lite build takes the medium as its
                // trailing positional argument and has no such option.
                Emulator::AmspiritLite(_) => args.push(sna.to_string()),
                Emulator::CpcEmuPower(_v) => {
                    args.push(format!("--sna={sna}"));
                },
                Emulator::CapriceForever(_v) => {
                    args.push(format!("/SNA=\"{sna}\""));
                },
                // `-b=<machine>` boots it by itself (standalone mode), `-s` loads the snapshot
                Emulator::RetroVm(_) => {
                    args.push("-b=cpc6128".to_owned());
                    args.push("-s".to_owned());
                    args.push(emu.launch_fname(sna)?.to_string());
                },
                // it has no command-line option: its files are loaded from its menus
                Emulator::Cadence(_) => {
                    return Err("Cadence loads a snapshot from its menu only".to_owned());
                },
                // `--load-sna=PATH` (.sna v1-v3, see `1984 --help`), on a 6128 (its default
                // configuration can be a 464: the snapshot's 128K would be cut to 64K)
                Emulator::Emulator1984(_) => {
                    args.push("--6128".to_owned());
                    args.push(format!("--load-sna={sna}"));
                },
                // Only the last `--load` is kept, so the snapshot wins over a disc.
                Emulator::CpcSyntaxError(_) => {
                    args.push("--load".to_owned());
                    args.push(emu.launch_fname(sna)?.to_string());
                },
                Emulator::Koncepcja(_) => args.push(emu.launch_fname(sna)?.to_string()),
                // Its command line only takes discs and tapes: a snapshot is loaded from the window.
                Emulator::TuxApe(_) => {
                    return Err(
                        "TuxAPE cannot load a snapshot from its command line (File > Load Snapshot, Ctrl+F5)"
                            .to_owned()
                    );
                },
                Emulator::DrawnCpc(_) => {
                    return Err("DrawnCPC loads no snapshot: a disc or a tape only".to_owned());
                }
            }
        }

        if let Some(cpr) = &self.cartridge {
            match emu {
                Emulator::Bemu(_) => {
                    args.push("--cart".to_owned());
                    args.push(emu.launch_fname(cpr)?.to_string());
                },
                // the medium is their positional argument: a .cpr makes the machine a Plus
                // set in its configuration file (RobotHandle::launch)
                Emulator::Ace(_) => {},
                Emulator::AmspiritLite(_)
                | Emulator::Cpcec(_)
                | Emulator::Koncepcja(_) => args.push(emu.launch_fname(cpr)?.to_string()),
                Emulator::Winape(_) => args.push(emu.wine_compatible_fname(cpr)?.to_string()),
                // `--model` picks the machine (cpc464, cpc664, cpc6128, cpc6128plus, cpc464plus,
                // gx4000), `--cart` inserts the cartridge
                Emulator::CpcSyntaxError(_) => {
                    args.push("--model".to_owned());
                    args.push("cpc6128plus".to_owned());
                    args.push("--cart".to_owned());
                    args.push(emu.launch_fname(cpr)?.to_string());
                },
                Emulator::RetroVm(_) => {
                    return Err("Retro Virtual Machine has no CPC Plus".to_owned());
                },
                // Cadence: set in its settings file at launch (RobotHandle::launch)
                Emulator::Cadence(_) => {},
                Emulator::Emulator1984(_) => {
                    args.push("--6128plus".to_owned());
                    args.push(format!("--cartridge={}", emu.launch_fname(cpr)?));
                },
                // `-t 4` makes it a 6128+, but one that boots the CPC ROMs of its configuration
                // (ROM_BLOCK): neither its command line nor its configuration file take a .cpr
                Emulator::CpcEmu(_) => {
                    return Err("CPCEmu cannot insert a cartridge (its 6128+ boots the CPC ROMs)".to_owned());
                },
                _ => {
                    return Err(format!(
                        "{emu:?}: cpclib does not know how to insert a CPC+ cartridge"
                    ));
                }
            }
        }

        if let Some(crtc) = &self.crtc {
            match emu {
                Emulator::CpcEmuPower(_) => args.push(format!("--crtc={crtc}")),
                Emulator::CpcSyntaxError(_) => {
                    args.push("--crtc".to_owned());
                    args.push(crtc.to_string());
                },
                Emulator::Emulator1984(_) => args.push(format!("--crtc=type{crtc}")),
                Emulator::Koncepcja(_) => args.push(format!("--override=system.crtc_type={crtc}")),
                _ => {}
            }
        }

        // is it really usefull ? seems it is really done by playing with the conf files
        if !self.roms_configuration.is_empty() {
            match emu {
                Emulator::Bemu(_) => {
                    // `--rom SLOT=FILE`, the ROMs being written in the install folder.
                    // UniDOS needs its NVRAM (a Nova, kept in a file, else it runs "degraded"), the
                    // Albireo ROM, and AMSDOS elsewhere than its own slot 7.
                    let roms_folder = emu.roms_folder();
                    let mut slots: Vec<(&str, u8)> = Vec::new();
                    for rom in &self.roms_configuration {
                        match rom {
                            AmstradRom::Unidos => {
                                slots.extend([
                                    ("nova.rom", 1),
                                    ("unidos.rom", 7),
                                    ("albireo.rom", 27)
                                ]);
                                let nvram = roms_folder.join("nova_nvram.bin");
                                args.push("--nova".to_owned());
                                args.push(nvram.to_string());
                                // the AMSDOS ROM embedded in bemu, in a slot of its own
                                args.push("--rom".to_owned());
                                args.push("10=inner://amsdos".to_owned());
                            },
                            AmstradRom::Orgams => slots.extend(amstrad_rom_slot_files(*rom))
                        }
                    }
                    for (embedded_name, slot) in slots {
                        let dst = roms_folder.join(embedded_name);
                        ensure_embedded_rom_written(&dst, embedded_name)?;
                        args.push("--rom".to_owned());
                        args.push(format!("{slot}={dst}"));
                    }
                },
                Emulator::AmspiritLite(_) => {
                    // `-R/--rom-path` points at a directory of ROMs rather than
                    // naming them one by one, so a per-slot configuration has
                    // nowhere to go.
                    return Err("AMSpiriT Lite takes a ROM *directory* (--rom-path), not \
                         individual ROM slots"
                        .to_owned());
                },
                // `--rom-slot=N:PATH` (see `1984 --help`) loads a raw upper-
                // ROM image into a slot at launch - unlike Ace's own
                // `ace_conf` INI file (a side channel its own process reads
                // independently at startup), this only ever reaches 1984 as
                // a real CLI argument, so it has to be built here rather
                // than in `handle_arguments`'s Ace-only ROM-provisioning
                // block.
                //
                // Confirmed live, the hard way: a lone `ORGAMS.ROM` boots
                // and its `|O` RSX is recognized, but it answers "Missing
                // ROMs" - Orgams needs its `ORGEXT`/`MONOGAMS`/`BRICBRAC`
                // companions actually present too (all four together,
                // loaded straight from the official orgams-gg.zip release,
                // is what actually got the real editor on screen; the
                // versions this repo had bundled before were a different,
                // incompatible build that never worked here). Not Ace's own
                // `Orgams_FF240128.e0f`: that turned out, on inspection, to
                // be a 5-page flash/EEPROM container bundling these same
                // four ROMs behind Ace's own flash-chip emulation - native
                // 1984's flat, one-image-per-slot loading has no equivalent
                // for that, so it needs the four plain images individually.
                Emulator::Emulator1984(_) => {
                    for rom in &self.roms_configuration {
                        for (embedded_name, slot) in amstrad_rom_slot_files(*rom) {
                            let dst = emu.roms_folder().join(embedded_name);
                            ensure_embedded_rom_written(&dst, embedded_name)?;
                            args.push(format!("--rom-slot={slot}:{dst}"));
                        }
                    }
                },
                // CPCEC's own "profile" INI files (`highXX=filename`, XX in
                // hex, `filename` resolved relative to the profile's own
                // directory per CPCEC.TXT) are a disposable file passed as
                // a plain positional argument - unlike Ace/WinAPE's shared,
                // persistent config, nothing here survives between runs or
                // risks corrupting a real user setting.
                Emulator::Cpcec(_) => {
                    let roms_folder = emu.roms_folder();
                    let mut profile = String::new();
                    for rom in &self.roms_configuration {
                        for (embedded_name, slot) in amstrad_rom_slot_files(*rom) {
                            let dst = roms_folder.join(embedded_name);
                            ensure_embedded_rom_written(&dst, embedded_name)?;
                            profile.push_str(&format!("high{slot:02X}={embedded_name}\n"));
                        }
                    }
                    let profile_path = roms_folder.join("cpclib_orgams_profile.ini");
                    fs_err::write(&profile_path, profile)
                        .map_err(|e| format!("cannot write {profile_path}: {e}"))?;
                    args.push(profile_path.to_string());
                },
                // WinAPE's own `[ROMS]` section (`Upper(N)=name`, `.ROM`
                // implied, resolved relative to the `ROM` subfolder -
                // confirmed against a real `WinAPE.ini` already using
                // `Upper(7)=ParaDOS 1-2+` for `ROM/ParaDOS 1-2+.ROM`) is a
                // persistent, shared config file, same shape as Ace's own
                // `ace_conf` - written here with the plain `ini` crate
                // directly (no `AceConfig`-style wrapper needed just for
                // one section).
                Emulator::Winape(_) => {
                    let roms_folder = emu.roms_folder();
                    let ini_path = roms_folder
                        .parent()
                        .expect("the ROM subfolder always has a parent - the install root")
                        .join("WinAPE.ini");
                    let mut ini = Ini::load_from_file(&ini_path).unwrap_or_else(|_| Ini::new());
                    for rom in &self.roms_configuration {
                        for (embedded_name, slot) in amstrad_rom_slot_files(*rom) {
                            let basename = embedded_name
                                .trim_end_matches(".ROM")
                                .trim_end_matches(".rom");
                            let dst = roms_folder.join(format!("{basename}.ROM"));
                            ensure_embedded_rom_written(&dst, embedded_name)?;
                            ini.set_to(
                                Some("ROMS".to_owned()),
                                format!("Upper({slot})"),
                                basename.to_owned()
                            );
                        }
                    }
                    ini.write_to_file(&ini_path)
                        .map_err(|e| format!("cannot save {ini_path}: {e}"))?;
                },
                Emulator::Ace(_)
                | Emulator::CpcEmu(_)
                | Emulator::Amspirit(_)
                | Emulator::SugarBoxV2(_)
                | Emulator::CpcEmuPower(_)
                | Emulator::CapriceForever(_)
                | Emulator::RetroVm(_)
                | Emulator::Cadence(_)
                | Emulator::CpcSyntaxError(_)
                | Emulator::Koncepcja(_)
                | Emulator::DrawnCpc(_)
                | Emulator::TuxApe(_) => {
                    return Err(format!(
                        "ROM configuration is not yet supported for {emu:?}"
                    ));
                }
            }
        }

        if !self.debug_files.is_empty() {
            match emu {
                Emulator::Bemu(_) => {
                    for file in &self.debug_files {
                        args.push("--sym".to_owned());
                        args.push(emu.launch_fname(file)?.to_string());
                    }
                },
                Emulator::Ace(_) => {
                    let fname = merge_rasm_debug_to_tmp(&self.debug_files[..]).unwrap();
                    args.push(fname.to_string());
                },
                Emulator::Winape(_) => {
                    o.emit_stderr(
                        "Breapoints are currently ignored. TODO convert them in the appropriate format\n"
                    );
                    let mut sym_string = String::new();
                    for rasm_fname in &self.debug_files {
                        if !sym_string.is_empty() && !sym_string.ends_with('\n') {
                            sym_string.push('\n');
                        }
                        sym_string.push_str(&rasm_debug_to_winape_sym(rasm_fname).unwrap());
                    }

                    if !sym_string.is_empty() {
                        let tempfile = camino_tempfile::Builder::new()
                            .suffix(".winape.sym")
                            .tempfile()
                            .unwrap();
                        let path = tempfile.into_temp_path();
                        let path = path.keep().unwrap();
                        fs_err::write(&path, sym_string).unwrap();
                        let fname = emu.wine_compatible_fname(&path)?;
                        args.push(format!("/SYM:{fname}"));
                    }
                },
                _ => {
                    o.emit_stderr(
                        "Debug files are currently ignored. TODO convert them in the appropriate format\n"
                    )
                }
            }
        }

        // `--ram KB`: 64, 128... up to 576
        if let Some(memory) = &self.memory
            && let Emulator::Bemu(_) = emu
        {
            args.push("--ram".to_owned());
            args.push(memory.to_string());
        }

        if let Some(crtc) = &self.crtc
            && let Emulator::Bemu(_) = emu
        {
            args.push("--crtc".to_owned());
            args.push(crtc.to_string());
        }

        // bemu takes one `--type`: what the auto-type file and the auto-run request both type
        let mut bemu_typed = String::new();

        if let Some(memory) = &self.memory
            && let Emulator::Cpcec(_) = emu
        {
            let arg = match memory {
                64 => "-k0",
                128 => "-k1",
                192 => "-k2",
                320 => "-k3",
                576 => "-k4",
                1088 => "-k5",
                2112 => "-k6",
                _ => {
                    return Err(format!(
                        "Unsupported memory size {memory}KB for CPCEC (expected one of \
                         64/128/192/320/576/1088/2112)"
                    ));
                }
            };
            args.push(arg.to_owned());
        }

        // `--memory=KB` (see `1984 --help`): only 64/128/256/512/576 are
        // accepted - a different set from CPCEC's own above, confirmed live
        // against the real `--help` text, not assumed to match.
        if let Some(memory) = &self.memory
            && let Emulator::Emulator1984(_) = emu
        {
            if ![64, 128, 256, 512, 576].contains(memory) {
                return Err(format!(
                    "Unsupported memory size {memory}KB for 1984 (expected one of 64/128/256/512/576)"
                ));
            }
            args.push(format!("--memory={memory}"));
        }

        if let Some(ftype) = &self.auto_type {
            match emu {
                Emulator::Bemu(_) => {
                    bemu_typed.push_str(
                        &fs_err::read_to_string(ftype)
                            .map_err(|e| format!("Failed to read auto-type file `{ftype}`: {e}"))?
                            .replace("\r\n", "\n")
                    );
                    if !bemu_typed.ends_with('\n') {
                        bemu_typed.push('\n');
                    }
                },
                Emulator::Ace(_) => {
                    if let Some(ext) = ftype.extension()
                        && ext == "txt"
                    {
                        // ACE runs in its own folder: a relative path would not be found
                        args.push(emu.launch_fname(ftype)?.to_string());
                    }
                    else {
                        return Err(format!("`{ftype}` should end by .txt"));
                    }
                },
                Emulator::Emulator1984(_) => {
                    let text = fs_err::read_to_string(ftype)
                        .map_err(|e| format!("Failed to read auto-type file `{ftype}`: {e}"))?;
                    let text = text.replace('\n', "\\n");
                    args.push(format!("--paste={text}"));
                },
                // Typed after the medium is loaded; `\n` is Enter.
                Emulator::CpcSyntaxError(_) if drive_a.is_some() || self.snapshot.is_some() => {
                    let text = fs_err::read_to_string(ftype)
                        .map_err(|e| format!("Failed to read auto-type file `{ftype}`: {e}"))?;
                    args.push("--command".to_owned());
                    args.push(text.replace("\r\n", "\n").replace('\n', "\\n"));
                },
                // One `--autocmd` per line: each one ends with Enter.
                Emulator::Koncepcja(_) => {
                    let text = fs_err::read_to_string(ftype)
                        .map_err(|e| format!("Failed to read auto-type file `{ftype}`: {e}"))?;
                    for line in text.lines() {
                        args.push(format!("--autocmd={line}"));
                    }
                },
                _ => {
                    o.emit_stderr(&format!(
                        "Auto type file is currently ignored for this emulator {:?}\n",
                        emu
                    ))
                },
            }
        }

        if let Some(run) = &self.auto_run {
            match emu {
                Emulator::Bemu(_) => bemu_typed.push_str(&format!("run\"{run}\n")),
                Emulator::Ace(_) => {
                    args.push("-autoRunFile".to_owned());
                    args.push(run.clone())
                },
                Emulator::CpcEmu(_) => {
                    o.emit_stderr("auto_run is currently ignored for CPCEmu\n");
                },
                Emulator::Winape(_) => {
                    args.push(format!("/A:{run}"));
                },
                Emulator::Cpcec(_) => {
                    // is it automatic ?
                },
                Emulator::Amspirit(_) => {
                    args.push(format!("--run={run}"));
                },
                // `-T/--run <name>` types `RUN"<name>`; the short `-A` form
                // runs the first program on the medium instead.
                Emulator::AmspiritLite(_) => {
                    args.push(format!("--run={run}"));
                },
                Emulator::SugarBoxV2(_) => {
                    o.emit_stderr("auto_run is currently ignored for SugarBox v2\n");
                },
                Emulator::CpcEmuPower(_) => args.push(format!("--auto=RUN\"{run}")),
                Emulator::CapriceForever(_v) => {
                    args.push(format!("/Command=RUN\"\"{run}"));
                },
                Emulator::RetroVm(_) => {
                    o.emit_stderr("auto_run is currently ignored for RetroVM\n");
                },
                Emulator::Cadence(_) => {
                    o.emit_stderr("auto_run is currently ignored for Cadence\n");
                },
                Emulator::Emulator1984(_) => {
                    args.push(format!("--autostart={run}"));
                },
                // `--command` is typed once the medium given with `--load` is in.
                Emulator::CpcSyntaxError(_) => {
                    if drive_a.is_some() || self.snapshot.is_some() {
                        args.push("--command".to_owned());
                        args.push(format!("RUN\"{run}\\n"));
                    }
                    else {
                        o.emit_stderr(
                            "auto_run is ignored for CPCSyntaxError when no disc is loaded\n"
                        );
                    }
                },
                Emulator::Koncepcja(_) => args.push(format!("--autocmd=RUN\"{run}")),
                // no option to type or run anything
                Emulator::TuxApe(_) => {
                    o.emit_stderr("auto_run is currently ignored for TuxAPE\n");
                },
                // its Autostart button types the command itself; the robot can type it too
                Emulator::DrawnCpc(_) => {
                    o.emit_stderr("auto_run is currently ignored for DrawnCPC\n");
                }
            }
        }

        if !bemu_typed.is_empty() {
            args.push("--type".to_owned());
            args.push(bemu_typed.replace('\n', "\\n"));
        }

        Ok(args)
    }

    /// Generate args for Amspirit emulator using CSL script
    fn args_for_emu_amspirit_with_csl(&self, emu: &Emulator) -> Result<Vec<String>, String> {
        // Generate CSL script from configuration
        let csl_script: cpclib_csl::CslScript = self.clone().into();
        let absolute_path = write_csl_script_to_temp_file(&csl_script)?;

        // Get wine-compatible absolute path if needed
        let csl_path = emu.wine_compatible_fname(&absolute_path)?;
        let mut args = native_csl_args(emu, &csl_path);

        // SugarBoxV2::screenshot() (below, on SugarBoxV2UsedEmulator) talks
        // to the same JSON-over-TCP debug server an external debugger
        // integration elsewhere in this workspace uses to fetch a real
        // screen capture - it needs a debug server actually running to
        // connect to. Only
        // matters for this Robot-driven synthesis path, not for a user's
        // own pre-existing `.csl` file run via `run_csl_file` (which
        // reuses `native_csl_args` directly, unmodified).
        #[cfg(feature = "screenshot")]
        if let Emulator::SugarBoxV2(_) = emu {
            args.push("--ds".to_owned());
            args.push(SUGARBOX_ROBOT_DEBUG_SERVER_PORT.to_string());
        }

        Ok(args)
    }
}

/// A file for CPCemu's command line: its options start with `/`, so an
/// absolute Unix path (`/Users/...` reads as the option `/U`) is given
/// relative to the folder it runs in (its executable's, `RunInDir::AppDir`).
/// AMSpiriT Lite's configuration (`key=value` lines), in `~/.config/amspirit-lite`
fn amspiritlite_config_file() -> Option<std::path::PathBuf> {
    directories::BaseDirs::new().map(|d| {
        if cfg!(target_os = "windows") {
            d.config_dir().join("amspirit-lite").join("amspirit-lite.conf")
        }
        else {
            d.home_dir().join(".config").join("amspirit-lite").join("amspirit-lite.conf")
        }
    })
}

/// A 6128+ on CRTC 3 for a cartridge, else a 6128 on the CRTC asked for (0 by default)
fn amspiritlite_set_machine(conf: &EmulatorConf) -> Result<(), String> {
    let Some(file) = amspiritlite_config_file()
    else {
        return Ok(());
    };
    let (model, crtc) = if conf.cartridge.is_some() {
        ("6128+", 3)
    }
    else {
        ("6128", conf.crtc.unwrap_or_default() as u8)
    };
    set_flat_keys(&file, &[("cpc_model", model.to_owned()), ("crtc", crtc.to_string())])
}

/// Sets `key=value` lines of a flat configuration file (the others kept, the missing ones added)
fn set_flat_keys(file: &std::path::Path, wanted: &[(&str, String)]) -> Result<(), String> {
    let content = std::fs::read_to_string(file).unwrap_or_default();
    let mut done = vec![false; wanted.len()];
    let mut lines: Vec<String> = content
        .lines()
        .map(|line| {
            if let Some((key, _)) = line.split_once('=')
                && let Some(i) = wanted.iter().position(|(k, _)| *k == key.trim())
            {
                done[i] = true;
                format!("{}={}", wanted[i].0, wanted[i].1)
            }
            else {
                line.to_owned()
            }
        })
        .collect();
    for (i, (key, value)) in wanted.iter().enumerate() {
        if !done[i] {
            lines.push(format!("{key}={value}"));
        }
    }
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    }
    std::fs::write(file, lines.join("\n") + "\n").map_err(|e| e.to_string())
}

/// Cadence's settings (an INI file: `[media] cartridge=`, `disk_a=`), in its data folder
fn cadence_settings_file() -> Option<std::path::PathBuf> {
    directories::BaseDirs::new().map(|d| d.data_dir().join("Cadence").join("settings.cfg"))
}

/// Puts the cartridge, or the disc of drive A, in Cadence's settings file (the other one removed)
fn cadence_set_media(conf: &EmulatorConf) -> Result<(), String> {
    let Some(file) = cadence_settings_file()
    else {
        return Err("Cadence: no data folder for its settings".to_owned());
    };
    let absolute = |p: &Utf8PathBuf| {
        std::path::absolute(p)
            .map(|p| p.display().to_string())
            .map_err(|e| e.to_string())
    };
    let cartridge = conf.cartridge.as_ref().map(absolute).transpose()?.unwrap_or_default();
    let disk_a = conf.drive_a.as_ref().map(absolute).transpose()?.unwrap_or_default();
    let wanted = [("cartridge", cartridge), ("disk_a", disk_a)];

    let content = std::fs::read_to_string(&file).unwrap_or_default();
    let mut lines: Vec<String> = Vec::new();
    let mut section = String::new();
    let mut done = [false; 2];
    let flush = |lines: &mut Vec<String>, section: &str, done: &mut [bool; 2]| {
        if section == "media" {
            for (i, (key, value)) in wanted.iter().enumerate() {
                if !done[i] {
                    lines.push(format!("{key}={value}"));
                    done[i] = true;
                }
            }
        }
    };
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            flush(&mut lines, &section, &mut done);
            section = trimmed[1..trimmed.len() - 1].to_owned();
        }
        else if section == "media"
            && let Some((key, _)) = trimmed.split_once('=')
            && let Some(i) = wanted.iter().position(|(k, _)| *k == key.trim())
        {
            lines.push(format!("{}={}", wanted[i].0, wanted[i].1));
            done[i] = true;
            continue;
        }
        lines.push(line.to_owned());
    }
    flush(&mut lines, &section, &mut done);
    if done.iter().any(|d| !d) {
        lines.push("[media]".to_owned());
        flush(&mut lines, "media", &mut done);
    }
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    }
    std::fs::write(&file, lines.join("\n") + "\n").map_err(|e| e.to_string())
}

fn cpcemu_fname(emu: &Emulator, p: &Utf8Path) -> Result<String, String> {
    let abspath = std::path::absolute(p).map_err(|e| e.to_string())?;
    if cfg!(target_os = "windows") {
        return Ok(abspath.display().to_string());
    }
    let exec = std::path::absolute(emu.configuration::<()>().exec_fname()).map_err(|e| e.to_string())?;
    let base = exec.parent().ok_or("CPCemu's executable has no folder")?;
    let base = base.components().collect_vec();
    let target = abspath.components().collect_vec();
    let common = base.iter().zip(&target).take_while(|(a, b)| a == b).count();
    let mut rel = std::path::PathBuf::new();
    for _ in common..base.len() {
        rel.push("..");
    }
    for c in &target[common..] {
        rel.push(c);
    }
    Ok(rel.display().to_string())
}

/// Serializes `script` and writes it to a fresh, kept (not
/// auto-deleted-on-drop) temp `.csl` file, returning its absolute path.
/// Shared by `EmulatorConf::args_for_emu_amspirit_with_csl` (a script
/// synthesized from scalar config fields) and `run_csl_file` (a user's own
/// `.csl` file, after `csl_interpreter::resolve_relative_paths` has
/// rewritten its paths to absolute) - both need "a real file on disk the
/// emulator can be pointed at", never the in-memory `CslScript` itself.
fn write_csl_script_to_temp_file(script: &cpclib_csl::CslScript) -> Result<Utf8PathBuf, String> {
    let csl_content = script.to_string();

    let tempfile = camino_tempfile::Builder::new()
        .suffix(".csl")
        .tempfile()
        .map_err(|e| format!("Failed to create temporary CSL file: {}", e))?;
    let temp_path_utf8 = tempfile.path().to_owned();

    fs_err::write(&temp_path_utf8, csl_content)
        .map_err(|e| format!("Failed to write CSL file: {}", e))?;

    // Keep the temporary file (prevent automatic deletion).
    let _kept = tempfile
        .into_temp_path()
        .keep()
        .map_err(|e| format!("Failed to keep temporary CSL file: {}", e))?;

    if temp_path_utf8.is_absolute() {
        Ok(temp_path_utf8)
    }
    else {
        let canonical = temp_path_utf8
            .canonicalize()
            .map_err(|e| format!("Failed to canonicalize CSL file path: {}", e))?;
        Utf8PathBuf::from_path_buf(canonical)
            .map_err(|p| format!("Invalid UTF-8 in canonical path: {:?}", p))
    }
}

/// Builds the launch args for `emu.accept_csl()`-shaped CSL support - the
/// flag shape is per-emulator, since their CLIs disagree on it (both
/// confirmed against each emulator's own documented flags): used both by
/// `EmulatorConf::args_for_emu_amspirit_with_csl` (a script synthesized
/// from an `EmulatorConf`) and `run_csl_file` (a user's own pre-existing
/// `.csl` file), so there is exactly one place that knows the shape.
fn native_csl_args(emu: &Emulator, csl_path: &Utf8Path) -> Vec<String> {
    match emu {
        // SugarboxV2: `-s, --csl <script>` - "Run a CSL script on start"
        // (Tom1975/SugarboxV2's own docs) - a space-separated value, not a
        // `--csl=` one.
        Emulator::SugarBoxV2(_) => vec!["--csl".to_string(), csl_path.to_string()],
        // AMSpiriT and everything else `accept_csl()` might cover in the
        // future default to the `--csl=<path>` shape already verified for
        // AMSpiriT.
        _ => vec![format!("--csl={csl_path}")]
    }
}

impl From<EmulatorConf> for cpclib_csl::CslScript {
    fn from(conf: EmulatorConf) -> Self {
        use cpclib_common::camino::Utf8PathBuf;
        use cpclib_csl::{CslInstruction, CslScriptBuilder, Drive, KeyOutput};

        let cwd = Utf8PathBuf::from_path_buf(std::env::current_dir().unwrap()).unwrap();
        // Start with builder with version 1.0
        let mut builder = CslScriptBuilder::new();

        // Set disk directory if any disk is configured
        if conf.drive_a.is_some() || conf.drive_b.is_some() {
            builder = builder
                .with_instruction(CslInstruction::disk_dir(cwd.clone()))
                .expect("There is a bug there");
        }

        // Insert disks if configured
        if let Some(drive_a) = conf.drive_a {
            builder = builder
                .with_instruction(CslInstruction::disk_insert(Drive::A, drive_a))
                .expect("There is a bug there");
        }

        if let Some(drive_b) = conf.drive_b {
            builder = builder
                .with_instruction(CslInstruction::disk_insert(Drive::B, drive_b))
                .expect("There is a bug there");
        }

        // Configure memory expansion if specified
        if let Some(memory) = conf.memory {
            builder = builder
                .with_instruction(CslInstruction::memory_exp(memory_to_csl_expansion(memory)))
                .expect("There is a bug there");
        }

        // Configure CRTC model if specified
        if let Some(crtc) = conf.crtc {
            builder = builder
                .with_instruction(CslInstruction::crtc_select(crtc.to_csl_model()))
                .expect("There is a bug there");
        }

        // a cartridge: the ASIC's CRTC, the machine a Plus
        if let Some(cpr) = conf.cartridge.clone() {
            if conf.crtc.is_none() {
                builder = builder
                    .with_instruction(CslInstruction::crtc_select(cpclib_csl::CrtcModel::Type3))
                    .expect("There is a bug there");
            }
            builder = builder
                .with_instruction(CslInstruction::rom_config(
                    cpclib_csl::RomType::Cartridge,
                    0,
                    cpr
                ))
                .expect("There is a bug there");
        }

        if conf.crtc.is_some() || conf.memory.is_some() || conf.cartridge.is_some() {
            builder = builder
                .with_reset(ResetType::Hard)
                .expect("There is a bug there");
        }

        // Set snapshot directory and load if configured
        if let Some(snapshot) = conf.snapshot {
            builder = builder
                .with_instruction(CslInstruction::snapshot_dir(cwd))
                .expect("There is a bug there")
                .with_instruction(CslInstruction::snapshot_load(snapshot))
                .expect("There is a bug there");
        }

        if conf.auto_run.is_some() || conf.auto_type.is_some() {
            builder = builder
                .with_instruction(CslInstruction::wait(19968 * 50))
                .expect("There is a bug there");
            builder = builder
                .with_instruction(CslInstruction::key_delay(70000, Some(70000), Some(400000)))
                .expect("There is a bug there");
        }

        // Add auto-run command if configured
        if let Some(auto_run) = conf.auto_run {
            let key_string = format!("RUN\"{}\n", auto_run);
            if let Ok(key_output) = KeyOutput::try_from(key_string.as_str()) {
                builder = builder
                    .with_instruction(CslInstruction::key_output(key_output))
                    .expect("Ther is a bug there");
            }
        }

        // Add auto-type file if configured
        if let Some(auto_type) = conf.auto_type {
            if false {
                builder = builder
                    .with_instruction(CslInstruction::key_from_file(auto_type))
                    .expect("There is a bug there");
            }
            else {
                let content =
                    fs_err::read_to_string(&auto_type).expect("Failed to read auto-type file");
                let key_output = KeyOutput::try_from(content.as_str())
                    .expect("Failed to convert auto-type content to KeyOutput");
                builder = builder
                    .with_instruction(CslInstruction::key_output(key_output))
                    .expect("There is a bug there");
            }
        }

        // Build the final script with version first
        builder.build().expect("Failed to build CSL script")
    }
}

pub fn start_emulator<E: EventObserver>(
    emu: &Emulator,
    conf: &EmulatorConf,
    o: &E
) -> Result<(), String> {
    let args = conf.args_for_emu(emu, o)?;
    spawn_emulator_with_args(emu, conf.transparent, &args, o)
}

/// The actual process-spawn primitive `start_emulator` builds its args for -
/// factored out so a caller that already has its own args (e.g. a raw
/// `--csl=<path>` for a natively-CSL-capable emulator, bypassing
/// `EmulatorConf::args_for_emu`'s synthesis entirely) can reuse the same
/// install-check-free spawn without going through an `EmulatorConf` at all.
fn spawn_emulator_with_args<E: EventObserver>(
    emu: &Emulator,
    #[cfg_attr(not(feature = "transparent-x11"), allow(unused_variables))] transparent: bool,
    args: &[String],
    o: &E
) -> Result<(), String> {
    let app = emu.configuration();

    let cmd = emu.get_command().into();
    #[cfg(feature = "transparent-x11")]
    let runner = if transparent {
        DelegatedRunner::new_transparent(app, cmd)
    }
    else {
        DelegatedRunner::new(app, cmd)
    };
    #[cfg(not(feature = "transparent-x11"))]
    let runner = DelegatedRunner::new(app, cmd);

    runner.inner_run(args, o)
}

/// Without the `screenshot` feature there is no window search (its crates find and capture
/// the windows): the keys go to the focused window.
#[cfg(not(feature = "screenshot"))]
fn find_window_to_drive(
    _emu: &Emulator,
    _conf: &EmulatorConf,
    _o: &dyn EventObserver
) -> Result<Option<EmuWindow>, String> {
    Ok(None)
}

/// The window to drive. `None` for an emulator driven through its own API (bemu).
#[cfg(feature = "screenshot")]
fn find_window_to_drive(
    emu: &Emulator,
    conf: &EmulatorConf,
    o: &dyn EventObserver
) -> Result<Option<EmuWindow>, String> {
    if matches!(emu, Emulator::Bemu(_)) {
        return Ok(None);
    }
    get_emulator_window(emu, conf, o).map(Some).ok_or_else(|| {
        format!(
            "No emulator window found for '{}'. The emulator may be on another desktop/workspace.",
            emu.get_command()
        )
    })
}

pub fn get_emulator_window(
    emu: &Emulator,
    _conf: &EmulatorConf,
    #[cfg_attr(
        not(any(feature = "transparent-x11", feature = "screenshot")),
        allow(unused_variables)
    )]
    o: &dyn EventObserver
) -> Option<EmuWindow> {
    // bemu is driven through its HTTP API: no window to find
    if matches!(emu, Emulator::Bemu(_)) {
        return None;
    }
    #[cfg(feature = "transparent-x11")]
    if conf.transparent {
        return Some(get_emulator_window_xvfb(emu, o));
    }
    #[cfg(feature = "screenshot")]
    return get_emulator_window_xcap(emu, o);

    #[cfg(not(feature = "screenshot"))]
    None
}

// XX this code seems buggy ATM it is unable to collect the window, no idea why
#[cfg(feature = "transparent-x11")]
fn get_emulator_window_xvfb(emu: &Emulator, o: &dyn EventObserver) -> EmuWindow {
    // get the latest x server. Lets' hope it is the virtual one of the transparent emulator
    let display = fs_err::read_dir("/tmp/.X11-unix")
        .unwrap()
        .filter_map(|f| f.ok())
        .filter(|f| f.file_name().to_str().unwrap().starts_with("X"))
        .map(|f| (f.file_name(), f.metadata().unwrap().created().unwrap()))
        .sorted_by_key(|f| f.1)
        .rev()
        .take(1)
        .map(|(f, _d)| f.to_str().unwrap()[1..].to_owned())
        .next()
        .unwrap();
    let display_nb = display.parse::<usize>().unwrap();
    // XX this part seems to work

    // XX next seem to not work :(
    // change the display to get the window list of the framebuffer
    let _backup_display = std::env::var("DISPLAY").unwrap();

    unsafe { std::env::set_var("DISPLAY", format!(":{}", &display)) };
    let windows = wmctrl::get_windows();

    let mut windows = windows
        .into_iter()
        .filter(|win| emu.window_name_corresponds(win.title()))
        .collect_vec();

    let window = match windows.len() {
        0 => None,
        1 => windows.pop(),
        _ => {
            o.emit_stderr("There are several available windows. I pick one, but it may be wrong\n");
            windows.pop()
        }
    };

    EmuWindow::Xvfb(display_nb, window)
}

#[cfg(feature = "screenshot")]
fn get_emulator_window_xcap(emu: &Emulator, o: &dyn EventObserver) -> Option<EmuWindow> {
    const MAX_ATTEMPTS: usize = 30;
    const RETRY_DELAY_MS: u64 = 200;

    for _ in 0..MAX_ATTEMPTS {
        if let Some(window) = get_emulator_window_xcap_once(emu, o) {
            return Some(window);
        }

        std::thread::sleep(Duration::from_millis(RETRY_DELAY_MS));
    }

    o.emit_stderr(&format!(
        "No window emulator found after {} ms\n",
        MAX_ATTEMPTS as u64 * RETRY_DELAY_MS
    ));

    None
}

#[cfg(feature = "screenshot")]
fn get_emulator_window_xcap_once(emu: &Emulator, o: &dyn EventObserver) -> Option<EmuWindow> {
    // Both were bare `.unwrap()`s - confirmed live to panic (killing the
    // whole calling actor thread, not just this one attempt) on a bare
    // Xvfb with no window manager running: `xcap::Window::all()` itself
    // fails there ("_NET_CLIENT_LIST_STACKING not supported" - it needs a
    // window manager to set that EWMH property, which a private, single-
    // app headless display deliberately has none of), and a window found
    // despite that could still lack a `_NET_WM_NAME`/`WM_NAME` title.
    // Neither is a reason to crash: `get_emulator_window_xcap`'s own
    // caller already retries up to 30 times, exactly for a transient
    // failure like this - so it's the same "return None, try again" as
    // "no windows found yet", not a panic.
    let Ok(windows) = xcap::Window::all()
    else {
        return None;
    };
    let mut windows = windows
        .into_iter()
        .filter_map(|win| {
            let title = win.title().ok()?;
            emu.window_name_corresponds(&title).then_some(win)
        })
        .collect_vec();

    let window = match windows.len() {
        0 => return None,
        1 => windows.pop().unwrap(),
        _ => {
            // the largest: a splash screen or a tool window may match as well
            o.emit_stderr("There are several available windows: I pick the largest\n");
            windows.sort_by_key(|w| {
                w.width().unwrap_or(0) as u64 * w.height().unwrap_or(0) as u64
            });
            windows.pop().unwrap()
        }
    };

    Some(EmuWindow::Xcap(window))
}

pub(crate) trait UsedEmulator: Sized {
    /// the default behavior consists in capturing the full window emulator.
    /// This can of course be tailored to get the emulated screen area
    #[cfg(feature = "screenshot")]
    fn screenshot(robot: &mut RobotImpl<Self>) -> EmuScreenShot
    where Self: Sized {
        robot.window.as_ref().map(|w| w.capture_image()).unwrap_or_else(|| {
            panic!("Emulator screenshot is not available for this emulator. This is a bug, please report it")
        })
    }

    /// The default behavior simulates host-level keystrokes (Enigo) into
    /// whichever window this Robot is driving. Tailored where an emulator
    /// has its own, more direct way to inject text.
    fn type_text(robot: &mut RobotImpl<Self>, s: &str)
    where Self: Sized {
        // the keys go to the window in front: without the emulator's own, they would go to
        // whatever has the focus (a terminal, an editor...)
        #[cfg(feature = "screenshot")]
        match robot.window.as_ref() {
            Some(w) => w.bring_to_front(),
            None => {
                eprintln!("no window of the emulator: \"{s}\" is not typed");
                return;
            }
        }
        robot.events_manager.type_text(s);
    }

    /// The default behavior is "not available": most emulators expose no
    /// way at all to peek at memory from outside a real debug session.
    /// Tailored where an emulator has its own API for it.
    #[cfg(feature = "screenshot")]
    fn read_memory(
        _robot: &mut RobotImpl<Self>,
        _address: u16,
        _count: u16
    ) -> Result<Vec<u8>, String>
    where
        Self: Sized
    {
        Err("This emulator has no memory-read facility reachable from Robot automation".to_owned())
    }

    /// See `read_memory`'s own doc comment - same reasoning, opposite direction.
    #[cfg(feature = "screenshot")]
    fn write_memory(
        _robot: &mut RobotImpl<Self>,
        _address: u16,
        _data: &[u8]
    ) -> Result<(), String>
    where
        Self: Sized
    {
        Err("This emulator has no memory-write facility reachable from Robot automation".to_owned())
    }

    /// The default behavior is "not available" - most emulators expose no
    /// way to load a snapshot file into an already-running instance from
    /// outside a real debug session. Tailored where an emulator has its
    /// own API for it.
    #[cfg(feature = "screenshot")]
    fn load_snapshot(_robot: &mut RobotImpl<Self>, _path: &Utf8Path) -> Result<(), String>
    where Self: Sized {
        Err(
            "This emulator has no snapshot-load facility reachable from Robot automation"
                .to_owned()
        )
    }

    /// See `load_snapshot`'s own doc comment - same reasoning, for discs.
    #[cfg(feature = "screenshot")]
    fn load_disc(_robot: &mut RobotImpl<Self>, _drive: u8, _path: &Utf8Path) -> Result<(), String>
    where Self: Sized {
        Err("This emulator has no disc-load facility reachable from Robot automation".to_owned())
    }

    /// See `load_snapshot`'s own doc comment - same reasoning, exporting
    /// the disc currently in a drive rather than inserting one. Returns
    /// the raw `.dsk` bytes; writing them to a file is the caller's job
    /// (mirrors `load_disc`/`load_snapshot` taking a path rather than
    /// bytes only in the direction each emulator's own API actually wants
    /// them).
    #[cfg(feature = "screenshot")]
    fn save_disc(_robot: &mut RobotImpl<Self>, _drive: u8) -> Result<Vec<u8>, String>
    where Self: Sized {
        Err("This emulator has no disc-save facility reachable from Robot automation".to_owned())
    }
}

/// The port `args_for_emu` passes to a Robot-launched ACE via
/// `-web_port` - `ace_api`'s functions need a fixed, known port to connect
/// to, same reasoning as `AMSPIRIT_LITE_ROBOT_WEB_PORT`/
/// `SUGARBOX_ROBOT_DEBUG_SERVER_PORT` above. Next free number after those
/// two (8765/8766).
#[cfg(feature = "screenshot")]
const ACE_ROBOT_WEB_API_PORT: u16 = 8767;

pub(crate) struct AceUsedEmulator {}
pub(crate) struct CpcecUsedEmulator {}
pub(crate) struct WinapeUsedEmulator {}
pub(crate) struct AmspiritUsedEmulator {}
pub(crate) struct SugarBoxV2UsedEmulator {}
pub(crate) struct CpcEmuPowerUsedEmulator {}
pub(crate) struct CpcEmuUsedEmulator {}
pub(crate) struct RetroVmUsedEmulator {}

pub(crate) struct CapriceForeverUsedEmulator {}
pub(crate) struct CadenceUsedEmulator {}
pub(crate) struct Emulator1984UsedEmulator {}
pub(crate) struct CpcSyntaxErrorUsedEmulator {}
pub(crate) struct KoncepcjaUsedEmulator {}
pub(crate) struct DrawnCpcUsedEmulator {}
pub(crate) struct TuxApeUsedEmulator {}
pub(crate) struct BemuUsedEmulator {}

impl UsedEmulator for AceUsedEmulator {
    // here we delegate the creation of screenshot to Ace to avoid some issues i do not understand
    #[cfg(feature = "screenshot")]
    fn screenshot(robot: &mut RobotImpl<Self>) -> Screenshot {
        let folder = robot.emu.screenshots_folder();
        let glob_pattern = folder.join("*.png");
        // A malformed glob pattern would be a structural bug (the pattern is
        // just a fixed "*.png" suffix), not a transient race - panicking
        // with a clear message is appropriate here, unlike the per-entry
        // races handled by `filter_map` below.
        let list_screenshots = || {
            glob::glob(glob_pattern.as_str())
                .unwrap_or_else(|e| panic!("Invalid glob pattern `{glob_pattern}`: {e}"))
                // Each entry can transiently fail to be read if the emulator
                // is mid-write/rename to the same directory; skip those
                // instead of crashing the whole capture over a race.
                .filter_map(|p| p.ok())
                .map(|p| p.as_path().to_owned())
                .collect::<HashSet<_>>()
        };
        let before_screenshots = list_screenshots();

        // handlekey press
        robot.type_key(HostKey::F10);

        // Bounded, not an infinite wait: confirmed live that a robot-driven
        // (rather than a human, interactively focused) session can leave
        // this F10 keypress never reaching ACE at all - e.g. the window
        // isn't focused the way a real user's own keypress would be - in
        // which case no new screenshot file ever appears and this used to
        // spin forever, hanging the whole session with no diagnostic at
        // all. Same "no better fallback, so panic past a deadline with a
        // clear message" idiom `retry_native_api_call` already uses
        // elsewhere in this file for the equivalent native-API-not-
        // responding case.
        //
        // When F10 gives nothing, the window itself is captured (its frame
        // included) rather than failing: a picture is still a picture.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut file = None;
        while file.is_none() {
            if std::time::Instant::now() >= deadline {
                if let Some(w) = robot.window.as_ref() {
                    return w.capture_image();
                }
                panic!(
                    "ACE screenshot via F10 never produced a new file in {folder} after 10s - \
                     is the emulator window focused? This is a bug, please report it"
                );
            }
            WindowEventsManager::wait_a_bit();
            let after_screenshots = list_screenshots();
            let mut new_screenshots = after_screenshots
                .difference(&before_screenshots)
                .cloned()
                .collect_vec();
            if !new_screenshots.is_empty() {
                file = Some(new_screenshots.pop().unwrap());
            }
        }

        let file = file.as_ref().unwrap();
        let image_deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut im = xcap::image::open(file);
        while im.is_err() {
            if std::time::Instant::now() >= image_deadline {
                panic!(
                    "ACE screenshot file {file:?} never became readable within 5s. This is a \
                     bug, please report it"
                );
            }
            WindowEventsManager::wait_a_bit();
            im = xcap::image::open(file);
        }
        let im = im.unwrap().into_rgba8();
        // Best-effort cleanup: the image is already decoded into `im` at
        // this point, so a locked/already-gone file here (e.g. the emulator
        // or an antivirus still holding it) shouldn't crash the capture -
        // it just leaves a harmless leftover screenshot file behind.
        let _ = fs_err::remove_file(file);
        im
    }

    #[cfg(feature = "screenshot")]
    fn read_memory(
        _robot: &mut RobotImpl<Self>,
        address: u16,
        count: u16
    ) -> Result<Vec<u8>, String> {
        Ok(retry_native_api_call(
            "ACE readMemory via its own web API",
            || ace_api::read_memory(ACE_ROBOT_WEB_API_PORT, address, count)
        ))
    }

    #[cfg(feature = "screenshot")]
    fn write_memory(_robot: &mut RobotImpl<Self>, address: u16, data: &[u8]) -> Result<(), String> {
        retry_native_api_call("ACE writeMemory via its own web API", || {
            ace_api::write_memory(ACE_ROBOT_WEB_API_PORT, address, data)
        });
        Ok(())
    }

    // Deliberately no retry loop here, matching `SugarBoxV2UsedEmulator`'s
    // own `load_snapshot`/`load_disc` - and doubly so for ACE, whose
    // `loadFile` has no error signal at all (see `ace_api::load_file`'s own
    // doc comment): retrying a call that always reports success either way
    // would only hide a real, silent failure behind a busy-wait, never fix
    // one.
    #[cfg(feature = "screenshot")]
    fn load_snapshot(_robot: &mut RobotImpl<Self>, path: &Utf8Path) -> Result<(), String> {
        ace_api::load_snapshot(ACE_ROBOT_WEB_API_PORT, path)
    }

    #[cfg(feature = "screenshot")]
    fn load_disc(_robot: &mut RobotImpl<Self>, drive: u8, path: &Utf8Path) -> Result<(), String> {
        ace_api::load_disc(ACE_ROBOT_WEB_API_PORT, drive, path)
    }
}

/// The port `args_for_emu` explicitly passes to a Robot-launched AMSpiriT
/// Lite via `--web-port` (its own documented out-of-the-box default,
/// deliberately not left to whatever `amspirit-lite.conf` the current user
/// happens to have saved) - the functions below need to know this port
/// with certainty, not guess at the user's own local configuration.
#[cfg(feature = "screenshot")]
const AMSPIRIT_LITE_ROBOT_WEB_PORT: u16 = 8765;

/// `AMSPIRIT_LITE_ROBOT_WEB_PORT`, unless `CPCLIB_AMSPIRITLITE_PORT` names
/// another one (8765 is a common port: another program may hold it).
#[cfg(feature = "screenshot")]
fn amspiritlite_robot_port() -> u16 {
    std::env::var("CPCLIB_AMSPIRITLITE_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(AMSPIRIT_LITE_ROBOT_WEB_PORT)
}

/// Retries `f` against AMSpiriT Lite/SugarBoxV2's own API for up to five
/// seconds - both web/debug servers bind very early in their boot
/// sequence, but a Robot method can in principle be called right after the
/// process is spawned, before either has had a chance to start listening.
/// Panics past the deadline: every caller here already has no better
/// fallback (that's exactly why it reached this native-API path rather
/// than the trait's own default behavior).
#[cfg(feature = "screenshot")]
fn retry_native_api_call<T>(what: &str, mut f: impl FnMut() -> Result<T, String>) -> T {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match f() {
            Ok(v) => return v,
            Err(e) if std::time::Instant::now() < deadline => {
                WindowEventsManager::wait_a_bit();
                let _ = e;
            },
            Err(e) => panic!("{what} failed: {e}. This is a bug, please report it")
        }
    }
}

impl UsedEmulator for AmspiritUsedEmulator {
    // Shared with full (non-Lite) AMSpiriT (see `Robot::new`'s comment on
    // why), which has no HTTP API of its own - only AmspiritLite gets each
    // native path below, the rest fall through to the trait's own default
    // behavior (window capture / Enigo keystrokes / "not available").
    #[cfg(feature = "screenshot")]
    fn screenshot(robot: &mut RobotImpl<Self>) -> Screenshot {
        if matches!(robot.emu, Emulator::AmspiritLite(_)) {
            return retry_native_api_call("AMSpiriT Lite screenshot via its own HTTP API", || {
                let png = amspiritlite_api::get_screenshot_png(amspiritlite_endpoint())?;
                xcap::image::load_from_memory(&png)
                    .map(|img| img.into_rgba8())
                    .map_err(|e| format!("Failed to decode AMSpiriT Lite screenshot PNG: {e}"))
            });
        }

        robot.window.as_ref().map(|w| w.capture_image()).unwrap_or_else(|| {
            panic!("Emulator screenshot is not available for this emulator. This is a bug, please report it")
        })
    }

    #[cfg(feature = "screenshot")]
    fn type_text(robot: &mut RobotImpl<Self>, s: &str) {
        if matches!(robot.emu, Emulator::AmspiritLite(_)) {
            return retry_native_api_call("AMSpiriT Lite keytype via its own HTTP API", || {
                amspiritlite_api::keytype(amspiritlite_endpoint(), s)
            });
        }

        robot.events_manager.type_text(s);
    }

    #[cfg(feature = "screenshot")]
    fn read_memory(
        robot: &mut RobotImpl<Self>,
        address: u16,
        count: u16
    ) -> Result<Vec<u8>, String> {
        if matches!(robot.emu, Emulator::AmspiritLite(_)) {
            return Ok(retry_native_api_call(
                "AMSpiriT Lite readMemory via its own HTTP API",
                || amspiritlite_api::read_memory(amspiritlite_endpoint(), address, count)
            ));
        }
        Err(
            "Full AMSpiriT (non-Lite) has no memory-read API reachable from Robot automation"
                .to_owned()
        )
    }

    #[cfg(feature = "screenshot")]
    fn write_memory(robot: &mut RobotImpl<Self>, address: u16, data: &[u8]) -> Result<(), String> {
        if matches!(robot.emu, Emulator::AmspiritLite(_)) {
            retry_native_api_call("AMSpiriT Lite writeMemory via its own HTTP API", || {
                amspiritlite_api::write_memory(amspiritlite_endpoint(), address, data)
            });
            return Ok(());
        }
        Err(
            "Full AMSpiriT (non-Lite) has no memory-write API reachable from Robot automation"
                .to_owned()
        )
    }

    // Deliberately no retry loop, same reasoning as SugarBoxV2UsedEmulator's
    // own load_snapshot/load_disc below: a bad path or a file the emulator
    // rejects is a real, non-transient failure the caller needs to see,
    // not something to paper over by retrying for 5 seconds and then
    // panicking.
    #[cfg(feature = "screenshot")]
    fn load_snapshot(robot: &mut RobotImpl<Self>, path: &Utf8Path) -> Result<(), String> {
        if matches!(robot.emu, Emulator::AmspiritLite(_)) {
            return amspiritlite_api::load_snapshot(amspiritlite_endpoint(), path);
        }
        Err(
            "Full AMSpiriT (non-Lite) has no snapshot-load API reachable from Robot automation"
                .to_owned()
        )
    }

    #[cfg(feature = "screenshot")]
    fn load_disc(robot: &mut RobotImpl<Self>, drive: u8, path: &Utf8Path) -> Result<(), String> {
        if matches!(robot.emu, Emulator::AmspiritLite(_)) {
            return amspiritlite_api::load_disc(amspiritlite_endpoint(), drive, path);
        }
        Err(
            "Full AMSpiriT (non-Lite) has no disc-load API reachable from Robot automation"
                .to_owned()
        )
    }

    // Deliberately no retry loop, unlike this impl's other native-API
    // calls: `amspiritlite_api::save_disc`'s own doc comment explains that
    // every attempt against a live 1.14.3 build answered
    // `{"error":"no disk or save failed"}` regardless of a real disk being
    // present - a functional error, not a "server not listening yet"
    // startup race `retry_native_api_call`'s 5-second-then-panic behavior
    // is meant for, so it would just retry a real failure for 5 seconds
    // and then panic on it instead of returning the emulator's own error
    // text to the caller.
    #[cfg(feature = "screenshot")]
    fn save_disc(robot: &mut RobotImpl<Self>, drive: u8) -> Result<Vec<u8>, String> {
        if matches!(robot.emu, Emulator::AmspiritLite(_)) {
            return amspiritlite_api::save_disc(amspiritlite_endpoint(), drive);
        }
        Err(
            "Full AMSpiriT (non-Lite) has no disc-save API reachable from Robot automation"
                .to_owned()
        )
    }
}

/// `AMSPIRIT_LITE_ROBOT_WEB_PORT` as the `http://host:port` shape
/// `amspiritlite_api`'s functions take.
#[cfg(feature = "screenshot")]
fn amspiritlite_endpoint() -> &'static str {
    // the port is fixed for the process, so this is fixed too -
    // leaked once rather than formatted on every single call.
    static ENDPOINT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ENDPOINT.get_or_init(|| format!("http://127.0.0.1:{}", amspiritlite_robot_port()))
}

/// The port `args_for_emu` gives to a Robot-launched bemu (`--debug-port`): its HTTP API is the
/// one of AMSpiriT Lite, so `amspiritlite_api` talks to it as is. Next free number after ACE's.
#[cfg(feature = "screenshot")]
const BEMU_ROBOT_PORT: u16 = 8768;

#[cfg(feature = "screenshot")]
fn bemu_endpoint() -> &'static str {
    static ENDPOINT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ENDPOINT.get_or_init(|| format!("http://127.0.0.1:{BEMU_ROBOT_PORT}"))
}

/// The port of CPCSyntaxError's command API for a Robot-launched instance (`--api=PORT`).
#[cfg(feature = "screenshot")]
const CPCSE_ROBOT_API_PORT: u16 = 8769;

/// One request to CPCSyntaxError's command API (a line of JSON each way).
#[cfg(feature = "screenshot")]
fn cpcse_request(cmd: serde_json::Value) -> Result<serde_json::Value, String> {
    use std::io::{BufRead, BufReader, Write};
    let stream = std::net::TcpStream::connect(("127.0.0.1", CPCSE_ROBOT_API_PORT))
        .map_err(|e| format!("CPCSyntaxError's command API: {e}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|e| e.to_string())?;
    let mut writer = stream.try_clone().map_err(|e| e.to_string())?;
    writer
        .write_all(format!("{cmd}\n").as_bytes())
        .map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    let answer: serde_json::Value =
        serde_json::from_str(line.trim()).map_err(|e| format!("{e}: {line}"))?;
    if answer.get("ok").and_then(|o| o.as_bool()) == Some(true) {
        Ok(answer)
    }
    else {
        Err(format!("CPCSyntaxError refused {cmd}: {answer}"))
    }
}

impl UsedEmulator for CadenceUsedEmulator {
    /// Cadence reads where a key is: the text is typed by the CPC keyboard's places
    fn type_text(robot: &mut RobotImpl<Self>, s: &str) {
        #[cfg(feature = "screenshot")]
        match robot.window.as_ref() {
            Some(w) => w.bring_to_front(),
            None => {
                eprintln!("no window of the emulator: \"{s}\" is not typed");
                return;
            }
        }
        robot.events_manager.type_text_by_place(s);
    }
}

impl UsedEmulator for CpcSyntaxErrorUsedEmulator {
    /// The emulated screen, from its command API (`screenshot file.png`); the window
    /// (its menus and panels included) when the API does not answer.
    #[cfg(feature = "screenshot")]
    fn screenshot(robot: &mut RobotImpl<Self>) -> Screenshot {
        let shot = (|| {
            let file = camino_tempfile::Builder::new()
                .suffix(".png")
                .tempfile()
                .map_err(|e| e.to_string())?
                .into_temp_path();
            let path = file.to_path_buf();
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                match cpcse_request(serde_json::json!({"cmd": "screenshot", "path": path.as_str()})) {
                    Ok(_) => break,
                    Err(e) if std::time::Instant::now() >= deadline => return Err(e),
                    Err(_) => std::thread::sleep(Duration::from_millis(250))
                }
            }
            xcap::image::open(&path)
                .map(|i| i.into_rgba8())
                .map_err(|e| format!("CPCSyntaxError's screenshot {path}: {e}"))
        })();
        match shot {
            Ok(img) => img,
            Err(_) => {
                robot.window.as_ref().map(|w| w.capture_image()).unwrap_or_else(|| {
                    panic!("Emulator screenshot is not available for this emulator. This is a bug, please report it")
                })
            }
        }
    }
}

impl UsedEmulator for BemuUsedEmulator {
    #[cfg(feature = "screenshot")]
    fn screenshot(_robot: &mut RobotImpl<Self>) -> Screenshot {
        retry_native_api_call("bemu screenshot via its own HTTP API", || {
            let png = amspiritlite_api::get_screenshot_png(bemu_endpoint())?;
            xcap::image::load_from_memory(&png)
                .map(|img| img.into_rgba8())
                .map_err(|e| format!("Failed to decode bemu screenshot PNG: {e}"))
        })
    }

    #[cfg(feature = "screenshot")]
    fn type_text(_robot: &mut RobotImpl<Self>, s: &str) {
        retry_native_api_call("bemu keytype via its own HTTP API", || {
            amspiritlite_api::keytype(bemu_endpoint(), s)
        })
    }

    #[cfg(feature = "screenshot")]
    fn read_memory(
        _robot: &mut RobotImpl<Self>,
        address: u16,
        count: u16
    ) -> Result<Vec<u8>, String> {
        Ok(retry_native_api_call("bemu readMemory via its own HTTP API", || {
            amspiritlite_api::read_memory(bemu_endpoint(), address, count)
        }))
    }

    #[cfg(feature = "screenshot")]
    fn write_memory(_robot: &mut RobotImpl<Self>, address: u16, data: &[u8]) -> Result<(), String> {
        retry_native_api_call("bemu writeMemory via its own HTTP API", || {
            amspiritlite_api::write_memory(bemu_endpoint(), address, data)
        });
        Ok(())
    }

    #[cfg(feature = "screenshot")]
    fn load_snapshot(_robot: &mut RobotImpl<Self>, path: &Utf8Path) -> Result<(), String> {
        amspiritlite_api::load_snapshot(bemu_endpoint(), path)
    }

    #[cfg(feature = "screenshot")]
    fn load_disc(_robot: &mut RobotImpl<Self>, drive: u8, path: &Utf8Path) -> Result<(), String> {
        amspiritlite_api::load_disc(bemu_endpoint(), drive, path)
    }

    #[cfg(feature = "screenshot")]
    fn save_disc(_robot: &mut RobotImpl<Self>, drive: u8) -> Result<Vec<u8>, String> {
        amspiritlite_api::save_disc(bemu_endpoint(), drive)
    }
}

/// The port `args_for_emu_amspirit_with_csl` explicitly passes to a
/// Robot-launched SugarBoxV2 via `--ds` - the functions below need a
/// fixed, known port to connect their own debug-server client to, same
/// reasoning as `AMSPIRIT_LITE_ROBOT_WEB_PORT` above. A different number
/// from that one: nothing stops a screenshot-capable Robot session and a
/// live external debug session from existing on the same machine at once,
/// and each needs its own port.
#[cfg(feature = "screenshot")]
const SUGARBOX_ROBOT_DEBUG_SERVER_PORT: u16 = 8766;

impl UsedEmulator for SugarBoxV2UsedEmulator {
    #[cfg(feature = "screenshot")]
    fn screenshot(_robot: &mut RobotImpl<Self>) -> Screenshot {
        retry_native_api_call("SugarBoxV2 screenshot via its own debug-server API", || {
            let png = sugarbox_api::get_screenshot_png(SUGARBOX_ROBOT_DEBUG_SERVER_PORT)?;
            xcap::image::load_from_memory(&png)
                .map(|img| img.into_rgba8())
                .map_err(|e| format!("Failed to decode SugarBoxV2 screenshot PNG: {e}"))
        })
    }

    #[cfg(feature = "screenshot")]
    fn read_memory(
        _robot: &mut RobotImpl<Self>,
        address: u16,
        count: u16
    ) -> Result<Vec<u8>, String> {
        Ok(retry_native_api_call(
            "SugarBoxV2 readMemory via its own debug-server API",
            || sugarbox_api::read_memory(SUGARBOX_ROBOT_DEBUG_SERVER_PORT, address, count)
        ))
    }

    #[cfg(feature = "screenshot")]
    fn write_memory(_robot: &mut RobotImpl<Self>, address: u16, data: &[u8]) -> Result<(), String> {
        retry_native_api_call(
            "SugarBoxV2 writeMemory via its own debug-server API",
            || sugarbox_api::write_memory(SUGARBOX_ROBOT_DEBUG_SERVER_PORT, address, data)
        );
        Ok(())
    }

    // Deliberately no retry loop here, unlike this impl's other native-API
    // calls: an invalid path or a file the emulator rejects (confirmed
    // live: a non-.sna file answers `{"status":"error","message":"snapshot
    // load failed: .."}`) is a real, meaningful, non-transient failure a
    // caller needs to see - `retry_native_api_call`'s 5-second-then-panic
    // behavior is for the narrow "server not listening yet" startup race,
    // not for "the emulator looked at this file and said no".
    #[cfg(feature = "screenshot")]
    fn load_snapshot(_robot: &mut RobotImpl<Self>, path: &Utf8Path) -> Result<(), String> {
        sugarbox_api::load_snapshot(SUGARBOX_ROBOT_DEBUG_SERVER_PORT, path)
    }

    #[cfg(feature = "screenshot")]
    fn load_disc(_robot: &mut RobotImpl<Self>, drive: u8, path: &Utf8Path) -> Result<(), String> {
        sugarbox_api::load_disc(SUGARBOX_ROBOT_DEBUG_SERVER_PORT, drive, path)
    }
}

/// A Robot session driving 1984js through its own robot bridge (see
/// `crate::web::robot_bridge`) instead of the `UsedEmulator`/`RobotImpl`
/// machinery every other emulator above uses.
///
/// Deliberately not another `RobotImpl<SomeUsedEmulator>`: that framework
/// assumes the window and events manager are handed in by a caller that
/// already found/spawned them (`Robot::new`), while this backend has to do
/// both itself - there is no native process for a caller to spawn first.
/// Keeping it a separate type costs one more `Robot`/`delegate!` arm and
/// touches none of the existing ten emulators' working code.
///
/// The window is real, not a fiction: launched in `--app=` mode (no tabs,
/// no address bar) under its own disposable Chrome profile so it is always a
/// genuinely new, trackable process - never a window handed off to a
/// browser already running - and found again afterwards by its page title.
/// Every native-bridge action above (screenshot/keytype/memory) never needed
/// it, but a native file dialog is a *native OS* dialog: nothing reachable
/// from page script is allowed to open one without a real, OS-level click
/// first, so the two load actions below go through the window and Enigo
/// after all - the same tools every other emulator here already uses, for
/// the one thing the bridge genuinely cannot do itself.
#[cfg(feature = "screenshot")]
pub(crate) struct Js1984Robot {
    server: crate::web::ServerHandle,
    window: Option<EmuWindow>,
    events_manager: WindowEventsManager,
    browser_pid: u32,
    // Kept alive for the session's whole lifetime and removed on drop, once
    // the browser holding it is gone - see `launch`'s own comment on why
    // this cannot be a stable, reused path. Also `close`'s own handle on
    // the whole process tree - see there.
    profile: camino_tempfile::Utf8TempDir
}

/// The port a Robot-launched 1984js robot bridge always serves on - fixed
/// for the same reason `AMSPIRIT_LITE_ROBOT_WEB_PORT`/
/// `SUGARBOX_ROBOT_DEBUG_SERVER_PORT` are: nothing here keeps the
/// `ServerHandle` reachable from anywhere but the `Js1984Robot` that owns
/// it, so a fixed, known port is what lets a fresh call find it again.
#[cfg(feature = "screenshot")]
const JS1984_ROBOT_PORT: u16 = 8767;

/// The page's own `<title>` - stable across upstream releases far more
/// reliably than anything about window decoration or process name, and the
/// same string an `--app=` window's OS title bar (if any) shows verbatim.
#[cfg(feature = "screenshot")]
const JS1984_WINDOW_TITLE: &str = "Javascript 1984";

/// Browsers tried, in order, for a real, trackable `--app=` window - the
/// first one found on this `PATH` wins.
#[cfg(feature = "screenshot")]
const APP_MODE_BROWSERS: &[&str] = &["google-chrome", "chromium", "chromium-browser"];

#[cfg(feature = "screenshot")]
impl Js1984Robot {
    /// Installs the robot-patched distribution if needed, serves it, and
    /// launches a browser on it in `--app=` mode - tracked by pid (so
    /// `close` can actually end the session) and found again by window
    /// title (so the two load actions can click into it).
    pub(crate) fn launch() -> Result<Robot, String> {
        let root = crate::web::robot_bridge::install()?;
        let server = crate::web::serve_on(&root, None, JS1984_ROBOT_PORT)
            .map_err(|e| format!("cannot serve 1984js for Robot automation: {e}"))?;
        let url = server.debug_url();

        // A fresh directory every launch, not a stable/reused one: Chromium
        // takes an exclusive `SingletonLock` inside its profile directory
        // for as long as it runs there, and refuses outright to start a
        // second time against a directory still holding one (confirmed
        // live: a reused profile directory from an earlier session made
        // every subsequent launch fail before the page ever loaded).
        let profile = camino_tempfile::tempdir()
            .map_err(|e| format!("cannot create a browser profile directory: {e}"))?;

        let mut child = None;
        for name in APP_MODE_BROWSERS {
            match std::process::Command::new(name)
                .arg(format!("--app={url}"))
                .arg(format!("--user-data-dir={}", profile.path()))
                .arg("--no-first-run")
                // Explicitly detached from whatever stdin/stdout/stderr this
                // process happens to have: a browser (and every subprocess
                // it forks - a renderer, a GPU process, a crash handler, ...)
                // otherwise inherits them and keeps them open for as long as
                // it runs, which is far longer than this process's own work
                // here - confirmed live: a caller piping this process's
                // output through anything that waits for EOF (`| tail`,
                // command substitution, ...) hangs forever once the actual
                // work is done, because the pipe itself never closes.
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                Ok(c) => {
                    child = Some(c);
                    break;
                },
                Err(_) => continue
            }
        }
        let child = child.ok_or_else(|| {
            format!(
                "no browser found to run 1984js in (tried {})",
                APP_MODE_BROWSERS.join(", ")
            )
        })?;
        let browser_pid = child.id();
        crate::child_registry::register_child_pid(browser_pid);

        let window = get_emulator_window_by_title(JS1984_WINDOW_TITLE, Duration::from_secs(30));

        let events_manager = Enigo::new(&Settings::default())
            .map_err(|e| format!("cannot create the input-injection backend: {e}"))?
            .into();

        Ok(Robot::Js1984(Self {
            server,
            window,
            events_manager,
            browser_pid,
            profile
        }))
    }

    pub fn screenshot(&mut self) -> Screenshot {
        let png = retry_native_api_call("1984js screenshot via its own robot bridge", || {
            js1984_robot_api::screenshot_png(&self.server)
        });
        xcap::image::load_from_memory(&png)
            .map(|img| img.into_rgba8())
            .unwrap_or_else(|e| panic!("Failed to decode 1984js screenshot PNG: {e}"))
    }

    pub fn type_text(&mut self, s: &str) {
        retry_native_api_call("1984js keytype via its own robot bridge", || {
            js1984_robot_api::keytype(&self.server, s)
        })
    }

    pub fn read_memory(&mut self, address: u16, count: u16) -> Result<Vec<u8>, String> {
        Ok(retry_native_api_call(
            "1984js readMemory via its own robot bridge",
            || js1984_robot_api::read_memory(&self.server, address, count)
        ))
    }

    pub fn write_memory(&mut self, address: u16, data: &[u8]) -> Result<(), String> {
        retry_native_api_call("1984js writeMemory via its own robot bridge", || {
            js1984_robot_api::write_memory(&self.server, address, data)
        });
        Ok(())
    }

    pub fn load_snapshot(&mut self, path: &Utf8Path) -> Result<(), String> {
        self.click_file_input("label[for=snapshotfile]", path)
    }

    pub fn load_disc(&mut self, drive: u8, path: &Utf8Path) -> Result<(), String> {
        let selector = match drive {
            0 => "label[for=diskAfile]",
            1 => "label[for=diskBfile]",
            _ => return Err(format!("1984js only has drives A and B, not drive {drive}"))
        };
        self.click_file_input(selector, path)
    }

    /// Clicks the visible label for a hidden `<input type=file>` - browsers
    /// treat that exactly like a real click on the input itself, the only
    /// way to open a native file dialog (see this struct's own doc comment).
    /// Then types the absolute path into it and confirms.
    ///
    /// Built and verified against a GTK file chooser (this workspace's own
    /// dev/CI environment): Ctrl+L turns it into a plain text field that
    /// accepts a full path directly, sidestepping the need to click through
    /// a folder tree, which would need knowing the dialog's own layout.
    fn click_file_input(&mut self, label_selector: &str, path: &Utf8Path) -> Result<(), String> {
        if !path.is_absolute() {
            return Err(format!(
                "{path} must be an absolute path - the file dialog's own starting folder is not \
                 something Robot automation controls"
            ));
        }

        let point = retry_native_api_call(
            "1984js file-input position via its own robot bridge",
            || js1984_robot_api::click_point(&self.server, label_selector)
        );

        // The bridge only knows the point within its own page - the OS
        // window's outer rectangle (this workspace's own, found once at
        // launch) is what turns that into a real screen position. All the
        // window-manager chrome here is assumed to be a title bar sitting
        // above the viewport, none of it to the side: true for the plain
        // X11 window manager this was verified against, and `--app=` mode
        // removes every other candidate (tabs, address bar, bookmarks) that
        // could otherwise add width.
        let EmuWindow::Xcap(window) = self.window.as_ref().ok_or_else(|| {
            "1984js's own window was never found; cannot click into it".to_owned()
        })?
        else {
            return Err("1984js's window is not the kind this can click into".to_owned());
        };
        let win_x = window
            .x()
            .map_err(|e| format!("cannot read the window's position: {e}"))?;
        let win_y = window
            .y()
            .map_err(|e| format!("cannot read the window's position: {e}"))?;
        let win_height = window
            .height()
            .map_err(|e| format!("cannot read the window's size: {e}"))?
            as i32;
        let chrome_top = win_height - point.inner_height;
        let x = win_x + point.x;
        let y = win_y + chrome_top + point.y;

        let WindowEventsManager::Enigo(enigo) = &mut self.events_manager;
        enigo
            .move_mouse(x, y, enigo::Coordinate::Abs)
            .map_err(|e| format!("cannot move the mouse to ({x}, {y}): {e}"))?;
        enigo
            .button(enigo::Button::Left, enigo::Direction::Click)
            .map_err(|e| format!("cannot click at ({x}, {y}): {e}"))?;

        // The native dialog is a separate OS window, outside both the
        // browser and the bridge's own reach - there is nothing to poll for
        // here, only a wait for it to actually appear before typing into it.
        std::thread::sleep(Duration::from_millis(800));

        self.events_manager.ctrl_char('l');
        WindowEventsManager::wait_a_bit();

        {
            let WindowEventsManager::Enigo(enigo) = &mut self.events_manager;
            // Character by character with a real wait between each, not
            // Enigo's own bulk `text()`: confirmed live that `text()` fires
            // fast enough to race the dialog's own live completion,
            // producing a corrupted path (a real character dropped mid-
            // string). Each one goes in as a plain Unicode key, not through
            // `type_text`/`HostKey::enigo()`: that mapping exists to
            // compensate a French/AZERTY physical keyboard against the
            // CPC's own emulated scancode matrix, for typing into the
            // *emulator* - this dialog is an ordinary native application
            // with no such matrix to compensate for, and reusing that
            // mapping here corrupted the path a different way (`.` arriving
            // as a literal `;`).
            for ch in path.as_str().chars() {
                enigo
                    .key(enigo::Key::Unicode(ch), enigo::Direction::Press)
                    .map_err(|e| format!("cannot type '{ch}': {e}"))?;
                WindowEventsManager::wait_a_bit();
                enigo
                    .key(enigo::Key::Unicode(ch), enigo::Direction::Release)
                    .map_err(|e| format!("cannot type '{ch}': {e}"))?;
                WindowEventsManager::wait_a_bit();
            }
            // This dialog is a long-lived desktop-portal service, not a
            // fresh process per launch, so its own recent-locations
            // completion accumulates across every Robot session that has
            // ever used it - confirmed live to append a leftover suggested
            // tail after typing, different every time depending on what
            // history happened to match. Select from the cursor to the end
            // of the field and delete it, clearing anything typing alone
            // left behind, before confirming.
            enigo
                .key(enigo::Key::Shift, enigo::Direction::Press)
                .map_err(|e| e.to_string())?;
            enigo
                .key(enigo::Key::End, enigo::Direction::Click)
                .map_err(|e| e.to_string())?;
            enigo
                .key(enigo::Key::Shift, enigo::Direction::Release)
                .map_err(|e| e.to_string())?;
            WindowEventsManager::wait_a_bit();
            enigo
                .key(enigo::Key::Delete, enigo::Direction::Click)
                .map_err(|e| e.to_string())?;
        }
        WindowEventsManager::wait_a_bit();
        // Two, not one: confirmed live that a single Return here only
        // resolves the typed text into a highlighted match, the same way
        // Tab-completion would - it takes a second one to actually activate
        // it and close the dialog. A generous wait in between, since this
        // second one has to reach a dialog that just finished resolving a
        // location, not one already idle and waiting for input.
        self.events_manager.type_key(HostKey::Return);
        std::thread::sleep(Duration::from_millis(500));
        self.events_manager.type_key(HostKey::Return);

        Ok(())
    }

    pub fn save_disc(&mut self, _drive: u8) -> Result<Vec<u8>, String> {
        // 1984js's own UI has no disc-save affordance at all (only "Save
        // SNA" for a full snapshot, and "Eject" for a disc) - confirmed by
        // reading its index.html, not assumed.
        Err("1984js has no disc-save facility reachable from Robot automation".to_owned())
    }

    pub fn close(&mut self) {
        crate::child_registry::deregister_child_pid(self.browser_pid);
        // Not just `kill_pid(self.browser_pid)`: confirmed live that killing
        // only the process this crate itself spawned leaves every one of
        // its own children running (a renderer, a GPU process, a zygote, a
        // crash handler, ...) - Chromium moves them into process groups of
        // their own, so killing the one pid this crate tracked does not
        // cascade to them the way it would for an ordinary child. Every one
        // of them carries this session's own, unique profile directory on
        // its command line (confirmed the same way), so matching on that
        // reaches the whole tree regardless of how it is grouped.
        #[cfg(unix)]
        let _ = std::process::Command::new("pkill")
            .args(["-9", "-f", self.profile.path().as_str()])
            .status();
        #[cfg(windows)]
        crate::child_registry::kill_pid(self.browser_pid);
    }
}

#[cfg(feature = "screenshot")]
impl OrgamsCapable for Js1984Robot {
    fn orgams_screenshot(&mut self) -> Screenshot {
        self.screenshot()
    }

    fn orgams_events_manager(&mut self) -> &mut WindowEventsManager {
        &mut self.events_manager
    }

    fn orgams_window(&self) -> Option<&EmuWindow> {
        self.window.as_ref()
    }
}

/// Retry-loop window lookup by title substring, matching
/// `get_emulator_window_xcap`'s own shape but for a window with no
/// corresponding `Emulator` value to match against.
#[cfg(feature = "screenshot")]
fn get_emulator_window_by_title(title: &str, timeout: Duration) -> Option<EmuWindow> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Ok(windows) = xcap::Window::all() {
            let found = windows
                .into_iter()
                .find(|w| w.title().map(|t| t.contains(title)).unwrap_or(false));
            if let Some(window) = found {
                return Some(EmuWindow::Xcap(window));
            }
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A Robot session driving the native `1984` binary through its own
/// `--monitor-pty` debug monitor, for `read_memory` - a plain-text,
/// minicom-compatible line protocol printed once to stdout at startup
/// (`1984: monitor PTY: /dev/pts/N`), independent of the emulator's own
/// window entirely. Unix-only: the flag's implementation is a real PTY, a
/// POSIX concept this crate does not try to emulate on Windows.
///
/// Screenshot and type_text fall back to the same window/Enigo automation
/// every other native emulator here already uses - genuinely unverified in
/// this workspace's own sandboxed desktop, where a real, live test found
/// that keyboard input does not reach this specific window at all (confirmed
/// three ways: a plain click, an explicit press/release pair, and `wmctrl
/// -a`'s own EWMH focus request - `_NET_ACTIVE_WINDOW` stayed 0x0 throughout).
/// That is an existing, pre-existing limitation class shared with every
/// other window-driven emulator here, not something this backend makes
/// worse, and not something fixable from this crate's side - screenshot
/// (pure pixel capture, no input needed) is unaffected either way.
///
/// `load_snapshot`/`load_disc` are a kill-and-respawn, not a live reload:
/// native 1984 has no such command in its own monitor, and the man page
/// lists `--load-sna`/`--disk-a`/`--disk-b` as startup-only flags. The
/// original launch's own extra arguments are remembered and replayed on
/// every respawn, so a Robot-launched session configured with ROM slots or
/// a specific model does not lose that configuration the first time a
/// snapshot loads.
#[cfg(all(feature = "screenshot", unix))]
pub(crate) struct Native1984Robot {
    child: std::process::Child,
    monitor: native1984_monitor::Monitor,
    window: Option<EmuWindow>,
    events_manager: WindowEventsManager,
    base_args: Vec<String>
}

#[cfg(all(feature = "screenshot", unix))]
const NATIVE_1984_WINDOW_TITLE: &str = "CPC";

#[cfg(all(feature = "screenshot", unix))]
impl Native1984Robot {
    /// `base_args` is whatever the caller wants every respawn to keep
    /// carrying (ROM slots, model, memory size, ...) - `--monitor-pty` and
    /// the disk/snapshot flags `load_snapshot`/`load_disc` set are added on
    /// top of it, never baked into it.
    pub(crate) fn launch(base_args: Vec<String>) -> Result<Robot, String> {
        let (child, monitor) = Self::spawn(&base_args)?;
        let window =
            get_emulator_window_by_title(NATIVE_1984_WINDOW_TITLE, Duration::from_secs(10));
        let events_manager = Enigo::new(&Settings::default())
            .map_err(|e| format!("cannot create the input-injection backend: {e}"))?
            .into();
        Ok(Robot::Native1984(Self {
            child,
            monitor,
            window,
            events_manager,
            base_args
        }))
    }

    fn spawn(
        args: &[String]
    ) -> Result<(std::process::Child, native1984_monitor::Monitor), String> {
        let app = Emulator::Emulator1984(Default::default())
            .configuration::<cpclib_common::event::DiscardObserver>();
        if !app.is_cached() {
            app.install(&cpclib_common::event::DiscardObserver)?;
        }
        let exe = app.exec_fname();

        let mut child = std::process::Command::new(exe.as_std_path())
            .args(args)
            .arg("--monitor-pty")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot launch native 1984 ({exe}): {e}"))?;

        // Confirmed live: the monitor-PTY announcement goes to *stderr*, not
        // stdout, despite `1984:` looking like an ordinary log prefix - a
        // first attempt piping stdout instead just hung forever waiting for
        // a line that was never going to arrive there.
        let stderr = child.stderr.take().expect("just set to piped");
        let mut reader = std::io::BufReader::new(stderr);
        let pty_path = {
            use std::io::BufRead;
            let mut found = None;
            for _ in 0..20 {
                let mut line = String::new();
                let n = reader
                    .read_line(&mut line)
                    .map_err(|e| format!("cannot read native 1984's startup output: {e}"))?;
                if n == 0 {
                    break;
                }
                if let Some(rest) = line.trim().strip_prefix("1984: monitor PTY: ") {
                    found = Some(rest.split_whitespace().next().unwrap_or(rest).to_owned());
                    break;
                }
            }
            found.ok_or_else(|| {
                let _ = child.kill();
                "native 1984 never printed its monitor PTY path - did --monitor-pty fail, or has \
                 this build's startup banner changed?"
                    .to_owned()
            })?
        };

        // Kept draining for the process's whole remaining life, on its own
        // thread: dropping this reader instead would close the pipe's read
        // end while the child still holds the write end open, and once its
        // kernel buffer fills up (nothing here reading it anymore), any
        // further stderr write blocks the emulator itself indefinitely -
        // the same class of hang this crate's own 1984js work found and
        // fixed by never piping a spawned browser's stdout unread in the
        // first place. Piped is unavoidable here (the PTY path is only
        // ever announced on stderr), so drained-forever is the fix instead.
        std::thread::spawn(move || {
            use std::io::BufRead;
            let mut sink = String::new();
            while reader.read_line(&mut sink).unwrap_or(0) > 0 {
                sink.clear();
            }
        });

        let monitor = native1984_monitor::connect(Utf8Path::new(&pty_path))?;
        Ok((child, monitor))
    }

    pub fn screenshot(&mut self) -> Screenshot {
        self.window
            .as_ref()
            .unwrap_or_else(|| panic!("native 1984's own window was never found"))
            .capture_image()
    }

    pub fn type_text(&mut self, s: &str) {
        self.events_manager.type_text(s);
    }

    pub fn read_memory(&mut self, address: u16, count: u16) -> Result<Vec<u8>, String> {
        self.monitor.read_memory(address, count)
    }

    pub fn write_memory(&mut self, _address: u16, _data: &[u8]) -> Result<(), String> {
        Err("native 1984's own debug monitor has no memory-write command".to_owned())
    }

    pub fn load_snapshot(&mut self, path: &Utf8Path) -> Result<(), String> {
        self.respawn_with(&[format!("--load-sna={path}")])
    }

    pub fn load_disc(&mut self, drive: u8, path: &Utf8Path) -> Result<(), String> {
        let flag = match drive {
            0 => format!("--disk-a={path}"),
            1 => format!("--disk-b={path}"),
            _ => {
                return Err(format!(
                    "native 1984 only has drives A and B, not drive {drive}"
                ));
            }
        };
        self.respawn_with(&[flag])
    }

    fn respawn_with(&mut self, extra: &[String]) -> Result<(), String> {
        let _ = self.child.kill();
        let _ = self.child.wait();

        let mut args = self.base_args.clone();
        args.extend(extra.iter().cloned());
        let (child, monitor) = Self::spawn(&args)?;
        self.child = child;
        self.monitor = monitor;
        // The old window died with the old process; find the new one.
        self.window =
            get_emulator_window_by_title(NATIVE_1984_WINDOW_TITLE, Duration::from_secs(10));
        Ok(())
    }

    pub fn save_disc(&mut self, _drive: u8) -> Result<Vec<u8>, String> {
        Err("native 1984 has no disc-save facility reachable from Robot automation".to_owned())
    }

    pub fn close(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(all(feature = "screenshot", unix))]
impl OrgamsCapable for Native1984Robot {
    fn orgams_screenshot(&mut self) -> Screenshot {
        self.screenshot()
    }

    fn orgams_events_manager(&mut self) -> &mut WindowEventsManager {
        &mut self.events_manager
    }

    fn orgams_window(&self) -> Option<&EmuWindow> {
        self.window.as_ref()
    }
}

pub(crate) struct RobotImpl<E: UsedEmulator> {
    pub(crate) window: Option<EmuWindow>,
    pub(crate) events_manager: WindowEventsManager,
    pub(crate) emu: Emulator,
    _emu: PhantomData<E>
}

impl<E: UsedEmulator> Deref for RobotImpl<E> {
    type Target = WindowEventsManager;

    fn deref(&self) -> &Self::Target {
        &self.events_manager
    }
}

impl<E: UsedEmulator> DerefMut for RobotImpl<E> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.events_manager
    }
}

pub(crate) enum Robot {
    Ace(RobotImpl<AceUsedEmulator>),
    Cpcec(RobotImpl<CpcecUsedEmulator>),
    Winape(RobotImpl<WinapeUsedEmulator>),
    Amspirit(RobotImpl<AmspiritUsedEmulator>),
    SugarboxV2(RobotImpl<SugarBoxV2UsedEmulator>),
    CpcEmuPower(RobotImpl<CpcEmuPowerUsedEmulator>),
    CpcEmu(RobotImpl<CpcEmuUsedEmulator>),
    RetroVm(RobotImpl<RetroVmUsedEmulator>),
    CapriceForever(RobotImpl<CapriceForeverUsedEmulator>),
    Cadence(RobotImpl<CadenceUsedEmulator>),
    Emulator1984(RobotImpl<Emulator1984UsedEmulator>),
    CpcSyntaxError(RobotImpl<CpcSyntaxErrorUsedEmulator>),
    Koncepcja(RobotImpl<KoncepcjaUsedEmulator>),
    DrawnCpc(RobotImpl<DrawnCpcUsedEmulator>),
    TuxApe(RobotImpl<TuxApeUsedEmulator>),
    Bemu(RobotImpl<BemuUsedEmulator>),
    #[cfg(feature = "screenshot")]
    Js1984(Js1984Robot),
    #[cfg(all(feature = "screenshot", unix))]
    Native1984(Native1984Robot)
}

/// Generates the `From<RobotImpl<_>> for Robot` boilerplate shared by every
/// emulator variant. Optionally also generates the trivial `UsedEmulator`
/// marker impl (default screenshot behavior) for emulators that need no
/// per-emulator override - `AceUsedEmulator`, `AmspiritUsedEmulator` and
/// `SugarBoxV2UsedEmulator` are the exceptions (each has a custom
/// `screenshot` impl above) and keep their own hand-written `UsedEmulator`
/// impl, so all three are listed with `robot_from_only`.
macro_rules! used_emulators {
    (robot_from_only: $($used:ident => $variant:ident),+ $(,)?) => {
        $(
            impl From<RobotImpl<$used>> for Robot {
                fn from(value: RobotImpl<$used>) -> Self {
                    Self::$variant(value)
                }
            }
        )+
    };
    ($($used:ident => $variant:ident),+ $(,)?) => {
        $(
            impl UsedEmulator for $used {}
        )+
        used_emulators!(robot_from_only: $($used => $variant),+);
    };
}

used_emulators!(
    robot_from_only:
    AceUsedEmulator => Ace,
    AmspiritUsedEmulator => Amspirit,
    SugarBoxV2UsedEmulator => SugarboxV2,
    BemuUsedEmulator => Bemu,
    CpcSyntaxErrorUsedEmulator => CpcSyntaxError,
    CadenceUsedEmulator => Cadence,
);
used_emulators! {
    CpcecUsedEmulator => Cpcec,
    WinapeUsedEmulator => Winape,
    CpcEmuPowerUsedEmulator => CpcEmuPower,
    CpcEmuUsedEmulator => CpcEmu,
    RetroVmUsedEmulator => RetroVm,
    CapriceForeverUsedEmulator => CapriceForever,
    Emulator1984UsedEmulator => Emulator1984,
    KoncepcjaUsedEmulator => Koncepcja,
    DrawnCpcUsedEmulator => DrawnCpc,
    TuxApeUsedEmulator => TuxApe,
}

impl<E: UsedEmulator> From<(Option<EmuWindow>, WindowEventsManager, &Emulator)> for RobotImpl<E> {
    fn from(value: (Option<EmuWindow>, WindowEventsManager, &Emulator)) -> Self {
        Self {
            window: value.0,
            events_manager: value.1,
            emu: value.2.clone(),
            _emu: PhantomData::<E>
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum OrgamsRobotAction<'a, 'b> {
    LoadOrImportAndEdit { src: &'a str },
    LoadOrImportAndSave { src: &'a str, tgt: &'b str },
    LoadOrImportAndAssembleJump { src: &'a str },
    LoadOrImportAndAssembleAndSave { src: &'a str, tgt: Option<&'b str> }
}

impl<'a, 'b> OrgamsRobotAction<'a, 'b> {
    pub fn new_edit(src: &'a str) -> Self {
        Self::LoadOrImportAndEdit { src }
    }

    pub fn new_jump(src: &'a str) -> Self {
        Self::LoadOrImportAndAssembleJump { src }
    }

    pub fn new_save_sources(src: &'a str, tgt: &'b str) -> Result<Self, String> {
        if !(tgt.ends_with(".o") || tgt.ends_with(".O")) {
            Err(format!("{tgt} is not a binary orgams file format"))
        }
        else {
            Ok(Self::LoadOrImportAndSave { src, tgt })
        }
    }

    pub fn new_export_sources(src: &'a str, tgt: &'b str) -> Result<Self, String> {
        if !(src.ends_with(".o") || src.ends_with(".O")) {
            Err(format!("{src} is not a binary orgams file format"))
        }
        else {
            Ok(Self::LoadOrImportAndSave { src, tgt })
        }
    }

    pub fn new_save_binary(src: &'a str, tgt: Option<&'b str>) -> Self {
        Self::LoadOrImportAndAssembleAndSave { src, tgt }
    }
}

impl OrgamsRobotAction<'_, '_> {
    pub fn src(&self) -> &str {
        match self {
            OrgamsRobotAction::LoadOrImportAndEdit { src, .. }
            | OrgamsRobotAction::LoadOrImportAndSave { src, .. }
            | OrgamsRobotAction::LoadOrImportAndAssembleJump { src, .. }
            | OrgamsRobotAction::LoadOrImportAndAssembleAndSave { src, .. } => src
        }
    }

    pub fn dst(&self) -> Option<&str> {
        match self {
            OrgamsRobotAction::LoadOrImportAndSave { tgt, .. } => Some(tgt),
            OrgamsRobotAction::LoadOrImportAndAssembleAndSave { tgt, .. } => *tgt,
            _ => None
        }
    }

    pub fn edit(&self) -> bool {
        matches!(self, OrgamsRobotAction::LoadOrImportAndEdit { .. })
    }

    pub fn jump(&self) -> bool {
        matches!(self, OrgamsRobotAction::LoadOrImportAndAssembleJump { .. })
    }

    pub fn save_orgams_binary_source(&self) -> Option<&str> {
        match self {
            OrgamsRobotAction::LoadOrImportAndSave { tgt, .. }
                if tgt.ends_with(".o") || tgt.ends_with(".O") =>
            {
                Some(tgt)
            },
            _ => None
        }
    }

    pub fn save_orgams_ascii_source(&self) -> Option<&str> {
        match self {
            OrgamsRobotAction::LoadOrImportAndSave { tgt, .. }
                if !(tgt.ends_with(".o") || tgt.ends_with(".O")) =>
            {
                Some(tgt)
            },
            _ => None
        }
    }

    pub fn save_orgams_binary(&self) -> Option<Option<&str>> {
        match self {
            OrgamsRobotAction::LoadOrImportAndAssembleAndSave { tgt, .. } => Some(*tgt),
            _ => None
        }
    }

    pub fn request_assembling(&self) -> bool {
        matches!(
            self,
            OrgamsRobotAction::LoadOrImportAndAssembleAndSave { .. }
                | OrgamsRobotAction::LoadOrImportAndAssembleJump { .. }
        )
    }
}

impl Robot {
    delegate::delegate! {
        to match self {
            Robot::Ace(r) => r,
            Robot::Cpcec(r) => r,
            Robot::Winape(r) => r,
            Robot::Amspirit(r) => r,
            Robot::SugarboxV2(r) => r,
            Robot::CpcEmuPower(r) => r,
            Robot::CpcEmu(r) => r,
            Robot::RetroVm(r) => r,
            Robot::CapriceForever(r) => r,
            Robot::Cadence(r) => r,
            Robot::Emulator1984(r) => r,
            Robot::CpcSyntaxError(r) => r,
            Robot::Koncepcja(r) => r,
            Robot::DrawnCpc(r) => r,
            Robot::TuxApe(r) => r,
            Robot::Bemu(r) => r,
            #[cfg(feature = "screenshot")]
            Robot::Js1984(r) => r,
            #[cfg(all(feature = "screenshot", unix))]
            Robot::Native1984(r) => r,
        } {
            #[cfg(feature = "screenshot")]
            fn handle_orgams(
                &mut self,
                drivea: Option<&str>,
                albireo: Option<&str>,
                action: OrgamsRobotAction<'_, '_>,
                o: &dyn EventObserver
            ) -> Result<(), String>;
            fn type_text(&mut self, s: &str);
            #[cfg(feature = "screenshot")]
            fn read_memory(&mut self, address: u16, count: u16) -> Result<Vec<u8>, String>;
            #[cfg(feature = "screenshot")]
            fn write_memory(&mut self, address: u16, data: &[u8]) -> Result<(), String>;
            #[cfg(feature = "screenshot")]
            fn load_snapshot(&mut self, path: &Utf8Path) -> Result<(), String>;
            #[cfg(feature = "screenshot")]
            fn load_disc(&mut self, drive: u8, path: &Utf8Path) -> Result<(), String>;
            #[cfg(feature = "screenshot")]
            fn save_disc(&mut self, drive: u8) -> Result<Vec<u8>, String>;
            #[cfg(feature = "screenshot")]
            fn screenshot(&mut self) -> Screenshot;
            fn close(&mut self);
        }

    }

    pub fn new(
        emu: &Emulator,
        window: Option<EmuWindow>,
        events_manager: WindowEventsManager
    ) -> Self {
        match emu {
            Emulator::Ace(_) => {
                RobotImpl::<AceUsedEmulator>::from((window, events_manager, emu)).into()
            },
            Emulator::CpcEmu(_) => {
                RobotImpl::<CpcEmuUsedEmulator>::from((window, events_manager, emu)).into()
            },
            Emulator::Cpcec(_) => {
                RobotImpl::<CpcecUsedEmulator>::from((window, events_manager, emu)).into()
            },
            Emulator::Winape(_) => {
                RobotImpl::<WinapeUsedEmulator>::from((window, events_manager, emu)).into()
            },
            Emulator::Amspirit(_) => {
                RobotImpl::<AmspiritUsedEmulator>::from((window, events_manager, emu)).into()
            },
            // Driven by the same window automation as its bigger sibling: the
            // Lite build presents the same CPC screen and keyboard.
            Emulator::AmspiritLite(_) => {
                RobotImpl::<AmspiritUsedEmulator>::from((window, events_manager, emu)).into()
            },
            Emulator::SugarBoxV2(_) => {
                RobotImpl::<SugarBoxV2UsedEmulator>::from((window, events_manager, emu)).into()
            },
            Emulator::CpcEmuPower(_) => {
                RobotImpl::<CpcEmuPowerUsedEmulator>::from((window, events_manager, emu)).into()
            },
            Emulator::RetroVm(_) => {
                RobotImpl::<RetroVmUsedEmulator>::from((window, events_manager, emu)).into()
            },
            Emulator::CapriceForever(_caprice_forever_version) => {
                RobotImpl::<CapriceForeverUsedEmulator>::from((window, events_manager, emu)).into()
            },
            Emulator::Cadence(_) => {
                RobotImpl::<CadenceUsedEmulator>::from((window, events_manager, emu)).into()
            },
            Emulator::Emulator1984(_) => {
                RobotImpl::<Emulator1984UsedEmulator>::from((window, events_manager, emu)).into()
            },
            Emulator::CpcSyntaxError(_) => {
                RobotImpl::<CpcSyntaxErrorUsedEmulator>::from((window, events_manager, emu)).into()
            },
            Emulator::Koncepcja(_) => {
                RobotImpl::<KoncepcjaUsedEmulator>::from((window, events_manager, emu)).into()
            },
            Emulator::TuxApe(_) => {
                RobotImpl::<TuxApeUsedEmulator>::from((window, events_manager, emu)).into()
            },
            Emulator::DrawnCpc(_) => {
                RobotImpl::<DrawnCpcUsedEmulator>::from((window, events_manager, emu)).into()
            },
            Emulator::Bemu(_) => {
                RobotImpl::<BemuUsedEmulator>::from((window, events_manager, emu)).into()
            },
        }
    }

    pub fn handle_raw_text<S: AsRef<str>>(&mut self, text: S) {
        let text = text.as_ref();
        let text = text.replace(r"\n", "\n");
        let text = &text;

        self.type_text(text);
    }
}

/// A dedicated, private Xvfb display, spawned so a headless [`RobotHandle`]
/// session never puts a window on the caller's real desktop - Linux only
/// (Xvfb has no Windows/macOS equivalent; this workspace targets all
/// three, so [`Self::spawn`] fails cleanly with a clear message on any
/// other `target_os` rather than silently doing nothing).
///
/// Overrides this **whole process's** `DISPLAY` environment variable for
/// as long as it's alive, restoring the original value on drop - not just
/// the spawned emulator's own env. `DISPLAY` is read in two different
/// places: the emulator child process reads it from its own inherited
/// environment (no extra plumbing needed there - `Command`/`CommandBuilder`
/// give a child a copy of the parent's env by default), but this crate's
/// own in-process window-discovery (`get_emulator_window_xcap`, via
/// `xcap`) and keystroke injection (`Enigo`) also read the *ambient*
/// `DISPLAY` at call time, from this same process - there is no per-call
/// override for either. Since env vars are process-wide, not per-thread,
/// mutating this while any other session (headless or not) might
/// concurrently be doing its own X11 work would be a real race - reading
/// or capturing the wrong display. **The caller (`cpclib-mcp`'s
/// `SessionManager`) is responsible for guaranteeing this handle's whole
/// lifetime is exclusive with every other session**, headless or not, not
/// just other headless ones - there is no way to make this safe to share
/// concurrently without either wrapping every X11-touching call in this
/// crate with a read/write lock (real, separate engineering, deliberately
/// out of scope here) or running capture in a dedicated subprocess per
/// session (likewise). A simple, honest "headless is exclusive with
/// everything" is the tradeoff made instead.
struct HeadlessDisplay {
    xvfb_child: std::process::Child,
    original_display: Option<String>
}

impl HeadlessDisplay {
    #[cfg(target_os = "linux")]
    fn spawn() -> Result<Self, String> {
        // The same convention `xvfb-run` itself uses to find a free slot:
        // a display `:N` is in use iff `/tmp/.X11-unix/XN` exists.
        let display_number = (1..10_000)
            .find(|n| !std::path::Path::new(&format!("/tmp/.X11-unix/X{n}")).exists())
            .ok_or_else(|| "no free X11 display number found under /tmp/.X11-unix".to_string())?;

        let xvfb_child = std::process::Command::new("Xvfb")
            .arg(format!(":{display_number}"))
            .arg("-screen")
            .arg("0")
            .arg("1024x768x24")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot spawn Xvfb (is it installed?): {e}"))?;

        // No IPC-based "ready" signal from Xvfb itself; a short fixed
        // settle sleep before anything tries to connect, same tradeoff
        // `RobotHandle::launch`'s own settle sleep already makes for the
        // emulator process itself.
        std::thread::sleep(Duration::from_millis(500));

        let original_display = std::env::var("DISPLAY").ok();
        // Safety: sound only because the caller guarantees exclusive
        // access to this whole process's X11-touching code for as long as
        // this `HeadlessDisplay` (and therefore this env override) is
        // alive - see this struct's own doc comment.
        unsafe {
            std::env::set_var("DISPLAY", format!(":{display_number}"));
        }

        Ok(Self {
            xvfb_child,
            original_display
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn spawn() -> Result<Self, String> {
        Err(
            "headless emulator sessions need Xvfb, which only exists on Linux - not supported on \
             this platform yet"
                .to_string()
        )
    }
}

impl Drop for HeadlessDisplay {
    fn drop(&mut self) {
        // Safety: same as `spawn`'s own override - this process's
        // DISPLAY is exclusively ours for this handle's whole lifetime,
        // and this is the end of it.
        unsafe {
            match &self.original_display {
                Some(v) => std::env::set_var("DISPLAY", v),
                None => std::env::remove_var("DISPLAY")
            }
        }
        let _ = self.xvfb_child.kill();
        let _ = self.xvfb_child.wait();
    }
}

/// A public, externally-nameable handle onto a live [`Robot`] session -
/// `Robot`/`RobotImpl`/`WindowEventsManager` are all `pub(crate)` (one
/// `enum` per emulator backend, with backend-specific variants that come
/// and go), so an external crate driving an emulator (e.g. an MCP server
/// wrapping this for an AI agent) has no way to name or construct a
/// `Robot` directly. This wraps one and re-exposes exactly the operations
/// `Robot` itself already delegates to its backend, nothing more - the
/// per-backend enum machinery stays private.
///
/// The optional second field is the private Xvfb display for a headless
/// session (`None` for a normal one) - declared *after* the `Robot` field
/// deliberately, since Rust drops struct fields in declaration order:
/// closing the emulator itself (which still wants a working display
/// connection to shut down cleanly) must happen before `HeadlessDisplay`
/// tears down the virtual display and restores the real one.
// The second field is never read - it exists purely to be *held*, so its
// `Drop` (tear down Xvfb, restore the real `DISPLAY`) runs at the right
// time. That's a real use, just not one the dead-code lint can see.
#[allow(dead_code)]
pub struct RobotHandle(Robot, Option<HeadlessDisplay>);

impl RobotHandle {
    /// Launches `emu` per `conf`, waits for its window (when one exists -
    /// some backends run headless from this crate's point of view), and
    /// returns a handle ready to drive it.
    ///
    /// `start_emulator` itself blocks until the emulator process *exits*
    /// (`ExternRunner::inner_run_redirected` calls `Child::wait()` - by
    /// design, for its normal foreground `bndbuild emu` use, where that's
    /// exactly the expected "run it in the foreground" behavior). A GUI
    /// emulator never exits on its own, so calling it synchronously here
    /// would mean this function - and the whole Robot session - could
    /// never become ready: confirmed live, this made `RobotHandle::launch`
    /// hang indefinitely for every backend (ACE reproduced directly; the
    /// same call path is shared by every other backend too). Spawned on
    /// its own thread and never joined instead, exactly like the CSL
    /// live-replay path (`handle_csl_script`, elsewhere in this file)
    /// already has to for the same reason: this call's only useful signal
    /// is the emulator's own stdout/stderr, already forwarded through `o`,
    /// not its `Result` - a launch failure (e.g. a missing binary) is
    /// still visible there, just not as an error returned from `launch`
    /// itself.
    ///
    /// `headless`: when true, spawns a dedicated, private Xvfb display
    /// first (Linux only) and runs the whole launch against it instead of
    /// the caller's real desktop - see [`HeadlessDisplay`]'s own doc
    /// comment for what this actually does and the exclusivity it
    /// requires from the caller. Use [`Self::launch`] for the normal,
    /// real-desktop case.
    pub fn launch_headless<E: EventObserver + Clone + 'static>(
        emu: &Emulator,
        conf: &EmulatorConf,
        o: &E
    ) -> Result<Self, String> {
        let headless_display = HeadlessDisplay::spawn()?;
        Self::launch_inner(emu, conf, o, Some(headless_display))
    }

    pub fn launch<E: EventObserver + Clone + 'static>(
        emu: &Emulator,
        conf: &EmulatorConf,
        o: &E
    ) -> Result<Self, String> {
        Self::launch_inner(emu, conf, o, None)
    }

    fn launch_inner<E: EventObserver + Clone + 'static>(
        emu: &Emulator,
        conf: &EmulatorConf,
        o: &E,
        headless_display: Option<HeadlessDisplay>
    ) -> Result<Self, String> {
        // ACE takes its machine from its configuration file, not its command line: a CPC
        // (the CRTC asked for, no cartridge) or a Plus (CRTC 3, the cartridge)
        if let Some(version) = emu.ace_version() {
            let mut ace_conf = AceConfig::open_or_default(version.config_file());
            ace_conf.sanitize();
            match &conf.cartridge {
                Some(cpr) => {
                    let cpr = std::path::absolute(cpr).map_err(|e| e.to_string())?;
                    ace_conf.select_crtc(Crtc::Three);
                    ace_conf.set("CARTRIDGE", cpr.display());
                },
                None => {
                    ace_conf.remove_cartridge();
                    ace_conf.select_crtc(conf.crtc.unwrap_or_default());
                }
            }
            ace_conf.save().map_err(|e| e.to_string())?;
        }
        // Cadence has no command line: it opens the media of its settings file, and runs a
        // cartridge as soon as it is inserted
        if let Emulator::Cadence(_) = emu {
            cadence_set_media(conf)?;
        }
        // AMSpiriT Lite remembers the machine of its last run (a cartridge leaves it a 6128+ on
        // CRTC 3): the machine asked for is written in its configuration file
        if let Emulator::AmspiritLite(_) = emu {
            amspiritlite_set_machine(conf)?;
        }

        let (t_emu, mut t_conf, t_o) = (emu.clone(), conf.clone(), o.clone());
        t_conf.robot_api = true;
        std::thread::spawn(move || {
            if let Err(e) = start_emulator(&t_emu, &t_conf, &t_o) {
                t_o.emit_stderr(&format!("emulator launch failed: {e}\n"));
            }
        });
        std::thread::sleep(Duration::from_secs(3));

        let window = get_emulator_window(emu, conf, o);

        let enigo_settings = {
            let mut settings = Settings {
                linux_delay: 1000 / 10,
                ..Default::default()
            };
            if let Some(EmuWindow::Xvfb(display, _)) = &window {
                settings.x11_display = Some(format!(":{display}"));
            }
            settings
        };
        let enigo = Enigo::new(&enigo_settings)
            .map_err(|e| format!("cannot create the input-injection backend: {e}"))?;
        let events = enigo.into();

        Ok(Self(Robot::new(emu, window, events), headless_display))
    }

    pub fn type_text(&mut self, s: &str) {
        self.0.type_text(s);
    }

    #[cfg(feature = "screenshot")]
    pub fn read_memory(&mut self, address: u16, count: u16) -> Result<Vec<u8>, String> {
        self.0.read_memory(address, count)
    }

    #[cfg(feature = "screenshot")]
    pub fn write_memory(&mut self, address: u16, data: &[u8]) -> Result<(), String> {
        self.0.write_memory(address, data)
    }

    #[cfg(feature = "screenshot")]
    pub fn load_snapshot(&mut self, path: &Utf8Path) -> Result<(), String> {
        self.0.load_snapshot(path)
    }

    #[cfg(feature = "screenshot")]
    pub fn load_disc(&mut self, drive: u8, path: &Utf8Path) -> Result<(), String> {
        self.0.load_disc(drive, path)
    }

    #[cfg(feature = "screenshot")]
    pub fn save_disc(&mut self, drive: u8) -> Result<Vec<u8>, String> {
        self.0.save_disc(drive)
    }

    /// PNG-encoded screenshot bytes - not the raw `image`/`xcap` buffer
    /// type, so a caller outside this crate never needs to depend on the
    /// exact same `image`/`xcap` version just to name the return type.
    #[cfg(feature = "screenshot")]
    pub fn screenshot(&mut self) -> Result<Vec<u8>, String> {
        let image = if self.1.is_some() {
            // Headless: capture the private Xvfb's own virtual screen
            // directly, rather than every per-backend `screenshot()`'s
            // usual window-discovery/window-capture path (`xcap::Window`,
            // or ACE's own F10+screenshot-folder mechanism). On a bare
            // Xvfb with no window manager - deliberately the case here,
            // see `HeadlessDisplay`'s own doc comment - window-based
            // capture either has nothing to enumerate (confirmed live:
            // `xcap::Window::all()` itself fails with "_NET_CLIENT_LIST_
            // STACKING not supported") or depends on window-manager-
            // mediated input focus a bare Xvfb never grants (ACE's F10
            // keystroke). None of that is needed here: with exactly one
            // app ever running on this private display (headless mode's
            // whole exclusivity guarantee - see `SessionManager::start`),
            // capturing the display's own monitor *is* capturing that
            // app's output, with no window enumeration involved at all.
            let monitors = xcap::Monitor::all()
                .map_err(|e| format!("cannot enumerate the private display's monitor: {e}"))?;
            let monitor = monitors.first().ok_or_else(|| {
                "the private headless display has no monitor to capture".to_string()
            })?;
            monitor
                .capture_image()
                .map_err(|e| format!("failed to capture the private display: {e}"))?
        }
        else {
            self.0.screenshot()
        };
        let mut bytes = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut bytes, xcap::image::ImageFormat::Png)
            .map_err(|e| format!("failed to encode screenshot as PNG: {e}"))?;
        Ok(bytes.into_inner())
    }

    pub fn close(&mut self) {
        self.0.close();
    }
}

impl<E: UsedEmulator> RobotImpl<E> {
    #[cfg(feature = "screenshot")]
    pub fn screenshot(&mut self) -> ImageBuffer<Rgba<u8>, Vec<u8>> {
        E::screenshot(self)
    }

    /// Inherent method, so it's picked over the `Deref`-to-`WindowEventsManager`
    /// one of the same name - lets `E::type_text` override the default
    /// Enigo-based behavior per emulator, same shape as `screenshot` above.
    pub fn type_text(&mut self, s: &str) {
        E::type_text(self, s);
    }

    #[cfg(feature = "screenshot")]
    pub fn read_memory(&mut self, address: u16, count: u16) -> Result<Vec<u8>, String> {
        E::read_memory(self, address, count)
    }

    #[cfg(feature = "screenshot")]
    pub fn write_memory(&mut self, address: u16, data: &[u8]) -> Result<(), String> {
        E::write_memory(self, address, data)
    }

    #[cfg(feature = "screenshot")]
    pub fn load_snapshot(&mut self, path: &Utf8Path) -> Result<(), String> {
        E::load_snapshot(self, path)
    }

    #[cfg(feature = "screenshot")]
    pub fn load_disc(&mut self, drive: u8, path: &Utf8Path) -> Result<(), String> {
        E::load_disc(self, drive, path)
    }

    #[cfg(feature = "screenshot")]
    pub fn save_disc(&mut self, drive: u8) -> Result<Vec<u8>, String> {
        E::save_disc(self, drive)
    }
}

impl<E: UsedEmulator> RobotImpl<E> {
    pub fn close(&mut self) {
        self.events_manager.alt_key(HostKey::F4);

        // A window that does not answer to Alt+F4 (the emulators driven by
        // their own API, most of the time) must not be left running: it keeps
        // its port, and the next launch then talks to the wrong instance.
        // Give it a moment to close by itself, then end what is left.
        std::thread::sleep(Duration::from_millis(500));
        crate::child_registry::kill_all_children();
    }
}

/// Everything needed to drive Orgams (the editor/assembler running
/// *inside* the emulated CPC) through pixel-color polling and keyboard
/// automation - originally a set of inherent methods on `RobotImpl<E>`
/// only, factored into a trait so `Js1984Robot` and `Native1984Robot`
/// (neither of which is a `RobotImpl<E>` - see their own doc comments for
/// why) can reuse the exact same, delicately-tuned logic instead of a
/// second copy. Every provided method here is ported verbatim from what
/// used to be inherent methods directly on `RobotImpl<E>` - only the
/// three required methods below changed shape (a screenshot/events-
/// manager/window accessor instead of direct field access or an
/// `E: UsedEmulator` type parameter), so this is a pure reshaping, not a
/// behavior change, for every existing caller (Ace, WinAPE, ...).
#[cfg(feature = "screenshot")]
trait OrgamsCapable {
    fn orgams_screenshot(&mut self) -> Screenshot;
    fn orgams_events_manager(&mut self) -> &mut WindowEventsManager;
    fn orgams_window(&self) -> Option<&EmuWindow>;

    fn unidos_select_drive(&mut self, drivea: Option<&str>, albireo: Option<&str>) {
        if drivea.is_some() {
            self.orgams_events_manager().type_text("load\"dfa:");
            self.orgams_events_manager().r#return();
        }
        else if albireo.is_some() {
            self.orgams_events_manager().type_text("load\"sd:");
            self.orgams_events_manager().r#return();
        }
        else {
            panic!("No storage selected");
        }
    }

    fn handle_orgams(
        &mut self,
        drivea: Option<&str>,
        albireo: Option<&str>,
        action: OrgamsRobotAction<'_, '_>,
        o: &dyn EventObserver
    ) -> Result<(), String> {
        // we assume that we do not need to select the window as well launched it. it is already selected

        self.unidos_select_drive(drivea, albireo);
        let mut res;

        // Handle file loading
        let src = action.src();
        res = if src.ends_with('o') || src.ends_with('O') {
            // here we directly load an orgams file
            self.orgams_load(src, o)
        }
        else {
            // here we need to import
            self.orgams_import(src, o)
        }
        .map_err(|screen| (format!("Error while loading {src}"), screen));

        // if file has been loaded, handle next action
        if res.is_ok() {
            // need to update res
            res = {
                if action.edit() {
                    // No need to do more when we want to edit a file
                    Ok(())
                }
                else if let Some(dst) = action.save_orgams_binary_source() {
                    self.orgams_save_source(dst, o)
                        .map_err(|screen| ("Error while saving sources".to_string(), screen))
                }
                else if let Some(dst) = action.save_orgams_ascii_source() {
                    self.orgams_export_source(dst, o).map_err(|screen| {
                        (format!("Error while exporting source to {dst}"), screen)
                    })
                }
                else {
                    // we want to assemble the file
                    self.orgams_assemble(src, o)
                        .map_err(|screen| ("Error while assembling".to_string(), screen))
                        .and_then(|_| {
                            if action.jump() {
                                self.orgams_jump()
                                    .map_err(|screen| ("Error while jumping".to_string(), screen))
                            }
                            else {
                                self.orgams_save(action.dst(), o).map_err(|screen| {
                                    ("Error while saving binary".to_string(), screen)
                                })
                            }
                        })
                }
            }
        };

        res.map_err(|(msg, screen)| {
            let path = {
                let tempfile = camino_tempfile::Builder::new()
                    .prefix("bnd_stuff")
                    .suffix(".png")
                    .tempfile()
                    .unwrap();
                let (_f, path) = tempfile.keep().unwrap();
                path
            };
            screen.save(&path).unwrap();
            open(&path).unwrap();
            format!("An error occurred.\n{msg}\nLook at {path}.")
        })
    }

    fn orgams_jump(&mut self) -> Result<(), Screenshot> {
        self.orgams_events_manager().type_char('j');
        Ok(())
    }

    fn orgams_wait_import(&mut self, o: &dyn EventObserver) -> Result<(), Screenshot> {
        self.orgams_wait_save(o)
    }

    fn orgams_wait_save(&mut self, o: &dyn EventObserver) -> Result<(), Screenshot> {
        loop {
            let screen = self.orgams_screenshot();
            let coord_of_interest = (0, 48);
            let pix_of_interest = screen.get_pixel(coord_of_interest.0, coord_of_interest.1);

            if !(pix_of_interest == &Rgba([1, 1, 1, 255])
                || pix_of_interest == &Rgba([1, 2, 1, 255]))
            {
                o.emit_stdout("  done.\n");
                return Ok(()); // success
            }

            let coord_of_interest = (56, 508); // XXX Plus (63, 508)
            let pix_of_interest = screen.get_pixel(coord_of_interest.0, coord_of_interest.1);
            if pix_of_interest == &Rgba([247, 247, 247, 255])
                || pix_of_interest == &Rgba([255, 243, 249, 255])
            {
                return Err(screen);
            }
        }
    }

    fn orgams_save_source(&mut self, dst: &str, o: &dyn EventObserver) -> Result<(), Screenshot> {
        self.orgams_events_manager().ctrl_char('s');
        self.orgams_events_manager().type_text(dst);
        self.orgams_events_manager().r#return();

        std::thread::sleep(Duration::from_millis(3000 / 2)); // we consider it takes at minimum to assemble a file
        self.orgams_wait_save(o)
    }

    fn orgams_export_source(&mut self, dst: &str, o: &dyn EventObserver) -> Result<(), Screenshot> {
        self.orgams_events_manager().ctrl_char('e');
        self.orgams_events_manager().type_text(dst);
        self.orgams_events_manager().r#return();

        std::thread::sleep(Duration::from_millis(1000 / 2));
        self.orgams_events_manager().type_char('W');

        std::thread::sleep(Duration::from_millis(3000 / 2)); // we consider it takes at minimum to assemble a file
        self.orgams_wait_save(o)
    }

    fn orgams_save(&mut self, dst: Option<&str>, o: &dyn EventObserver) -> Result<(), Screenshot> {
        o.emit_stdout("> Save result\n");
        // handle saving
        self.orgams_events_manager().type_char('b');
        std::thread::sleep(Duration::from_millis(2000));
        if let Some(dst) = dst {
            self.orgams_events_manager().type_text(dst);
            self.orgams_events_manager().r#return();
        }
        else {
            self.orgams_events_manager().r#return();
            std::thread::sleep(Duration::from_millis(1000));
            self.orgams_events_manager().r#return();
        }
        o.emit_stdout("  Filename provided.\n");

        // wait save is done
        std::thread::sleep(Duration::from_millis(3000 / 2)); // we consider it takes at minimum to assemble a file
        self.orgams_wait_save(o)
    }

    fn orgams_import(&mut self, src: &str, o: &dyn EventObserver) -> Result<(), Screenshot> {
        self.orgams_events_manager().type_text("ùo");
        self.orgams_events_manager().r#return();

        std::thread::sleep(Duration::from_secs(1)); // we wait one second for orgams loading

        self.orgams_events_manager().ctrl_char('i');
        std::thread::sleep(Duration::from_secs(1)); // we wait one second for orgams loading

        self.orgams_events_manager().type_text(src);
        self.orgams_events_manager().r#return();

        self.orgams_wait_import(o)
    }

    fn orgams_load(&mut self, src: &str, o: &dyn EventObserver) -> Result<(), Screenshot> {
        // Open orgams
        o.emit_stdout(&format!("> Launch orgams and open file \"{src}\"\n"));

        // French setup ?
        let chars = "ùo,\"".to_owned() + src + "\"";
        self.orgams_events_manager().type_text(chars.as_str());
        self.orgams_events_manager().r#return();

        let res = self.wait_orgams_loading();
        o.emit_stdout("  done.\n");

        res
    }

    fn orgams_assemble(&mut self, src: &str, o: &dyn EventObserver) -> Result<(), Screenshot> {
        o.emit_stdout(&format!("> Assemble {src}\n"));
        self.orgams_events_manager().ctrl_char('1');

        self.wait_orgams_assembling();
        o.emit_stdout("  done.\n");

        let result: Screenshot = self.orgams_window().unwrap().capture_image();

        if result
            .pixels()
            .any(|p| p == &Rgba([99, 247, 99, 255]) || p == &Rgba([113, 243, 107, 255]))
        {
            Ok(())
        }
        else {
            Err(result)
        }
    }

    fn wait_orgams_assembling(&mut self) {
        let coord_of_interest = (0, 200);
        let mut finished = false;
        while !finished {
            std::thread::sleep(Duration::from_millis(1000 / 10));
            let screen = self.orgams_screenshot();
            let pix_of_interest = screen.get_pixel(coord_of_interest.0, coord_of_interest.1);

            finished = !(pix_of_interest == &Rgba([1, 1, 1, 255])
                || pix_of_interest == &Rgba([1, 2, 1, 255]));
        }
    }

    fn wait_orgams_loading(&mut self) -> Result<(), Screenshot> {
        #[derive(PartialEq)]
        enum State {
            Basic,
            Loading,
            Loaded
        }

        // we check a specific pixel that goes from blue to black then purple
        let mut state = State::Basic;
        while state != State::Loaded {
            let screen = self.orgams_screenshot();
            let coord_of_interest = (8, 48); // 2 to work on Amstrad plus and old
            let pix_of_interest = screen.get_pixel(coord_of_interest.0, coord_of_interest.1);

            state = match state {
                State::Basic => {
                    if pix_of_interest == &Rgba([1, 1, 99, 255])
                        || pix_of_interest == &Rgba([1, 2, 107, 255])
                    {
                        State::Basic
                    }
                    else {
                        State::Loading
                    }
                },
                State::Loading => {
                    if pix_of_interest == &Rgba([1, 1, 1, 255])
                        || pix_of_interest == &Rgba([1, 2, 1, 255])
                    {
                        State::Loading
                    }
                    else {
                        State::Loaded
                    }
                },
                State::Loaded => State::Loaded
            };

            let coord_of_interest = (56, 508); // XXX Plus (63, 508)
            let pix_of_interest = screen.get_pixel(coord_of_interest.0, coord_of_interest.1);
            if pix_of_interest == &Rgba([247, 247, 247, 255])
                || pix_of_interest == &Rgba([255, 243, 249, 255])
            {
                return Err(screen);
            }

            std::thread::sleep(Duration::from_millis(1000 / 10));
        }

        Ok(())
    }
}

#[cfg(feature = "screenshot")]
impl<E: UsedEmulator> OrgamsCapable for RobotImpl<E> {
    fn orgams_screenshot(&mut self) -> Screenshot {
        E::screenshot(self)
    }

    fn orgams_events_manager(&mut self) -> &mut WindowEventsManager {
        &mut self.events_manager
    }

    fn orgams_window(&self) -> Option<&EmuWindow> {
        self.window.as_ref()
    }
}

#[derive(Parser, Debug)]
pub struct EmuCli {
    #[arg(
        short,
        long,
        help = "Completely hide the emulator window (not really tested ATM)",
        default_value = "false"
    )]
    transparent: bool,

    #[arg(
        short = 'a',
        long = "drivea",
        value_name = "DISCA",
        help = "Disc A image"
    )]
    drive_a: Option<String>,

    #[arg(
        short = 'b',
        long = "driveb",
        value_name = "DISCB",
        help = "Disc B image"
    )]
    drive_b: Option<String>,

    #[arg(
        long = "albireo",
        value_name = "FOLDER",
        help = "Albireo content (only for ACE) - WARNING. It is destructive as it completely replaces the existing content"
    )]
    albireo: Option<String>,

    #[arg(
        long = "snapshot",
        value_name = "SNAPSHOT",
        help = "Specify the snapshot to launch"
    )]
    snapshot: Option<String>,

    #[arg(
        long = "csl",
        value_name = "FILE",
        help = "Run this CSL (CPC Script Language) file. Emulators with native CSL support \
                (see Emulator::accept_csl) receive it directly; every other emulator is driven \
                through the CSL interpreter instead (see cpclib_runner::csl_interpreter) - only \
                leading disk/snapshot instructions and key_output/wait* are honored there.",
        conflicts_with_all = ["snapshot", "drive_a", "drive_b", "auto_run_file", "auto_type_file"]
    )]
    csl: Option<Utf8PathBuf>,

    #[arg(
        long = "csl-base-dir",
        value_name = "DIR",
        help = "Resolve --csl's script's own relative disk_insert/snapshot_load/etc. paths \
                against this directory instead of the --csl file's own parent directory. Set \
                automatically by editor integrations when the script is a temp copy of a file \
                that lives (and whose relative paths are meant to resolve) somewhere else.",
        requires = "csl"
    )]
    csl_base_dir: Option<Utf8PathBuf>,

    #[arg(short, long, value_parser = clap::builder::PossibleValuesParser::new(&["64", "128", "192", "256", "320", "576", "1088", "2112"]), help="Memory configuration")]
    memory: Option<String>,

    #[arg(short, long, value_parser = value_parser!(Crtc), help="Choice of the CRTC [possible values: 0, 1, 2, 3, 4]")]
    crtc: Option<Crtc>,

    #[arg(
        short,
        long,
        default_value = "ace",
        alias = "emu",
        help = "Which emulator to use [possible values: ace, winape, cpcec, amspirit, sugarbox, cpcemupower, cpcemu, caprice, cadence, emulator1984, rvm]"
    )]
    emulator: Emu,

    #[arg(short, long, action = ArgAction::SetTrue, help = "Keep the emulator open after the interaction")]
    keepemulator: bool,

    #[arg(short='C', long, action = ArgAction::SetTrue, help = "Clear the cache folder")]
    clear_cache: bool,

    #[arg(
        short = 'B',
        long,
        action = ArgAction::SetTrue,
        help = "Do not wait for the emulator window to close after the task completes (fire and forget)"
    )]
    background: bool,

    #[arg(short, long, action = ArgAction::Append, help = "rasm-compatible debug file (for ace ATM)")]
    debug: Vec<Utf8PathBuf>,

    #[arg(long, action= ArgAction::SetTrue)]
    break_on_bad_vbl: bool,

    #[arg(long, action= ArgAction::SetTrue)]
    break_on_bad_hbl: bool,

    #[arg(short='r', long, aliases = ["auto", "run", "autoRunFile"], action = ArgAction::Set, help = "The file to run" )]
    auto_run_file: Option<String>,

    #[arg(long, aliases = ["autotype", "type", "autoTypeFile"], action=ArgAction::Set, help = "The file that contains the text to type", conflicts_with="auto_run_file")]
    auto_type_file: Option<Utf8PathBuf>,

    #[arg(long, action=ArgAction::Append, help="List the ROMS to deactivate")]
    disable_rom: Vec<AmstradRom>,

    #[arg(long, action=ArgAction::Append, help="List the ROMS to activate")]
    enable_rom: Vec<AmstradRom>,

    #[command(subcommand)]
    command: Commands
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Emu {
    Ace,
    /// bemu, downloaded from the releases of github.com/rgiot/bemu
    Bemu,
    /// The portable AMSpiriT build - a different emulator from `Amspirit`,
    /// with its own releases and its own command line.
    Amspiritlite,
    Winape,
    Cpcec,
    Amspirit,
    Sugarbox,
    Cpcemupower,
    Cpcemu,
    Caprice,
    Cadence,
    #[value(alias = "cpcsyntaxerror")]
    Cpcse,
    Koncepcja,
    /// DrawnCPC, a CPC 6128 (a disc or a tape, no snapshot)
    Drawncpc,
    /// TuxAPE, a WinAPE-like emulator for Linux
    Tuxape,
    #[value(alias = "1984")]
    Emulator1984,
    /// The emscripten build of 1984, served in a browser rather than spawned.
    ///
    /// `run` serves it on loopback and opens a browser - there is no process
    /// to spawn - see [`Dispatch::of`]. An external debugger integration
    /// elsewhere in this workspace can attach to it separately, through its
    /// own, differently patched install.
    #[value(alias = "1984js")]
    Emulator1984Js,
    #[value(alias = "retrovm")]
    Rvm
}

/// One emulator, as an editor integration would want to offer it in a
/// picker: the exact CLI string this crate's own `--emulator` flag accepts
/// (via [`clap::ValueEnum`], never hand-derived, so it can't drift from
/// what `EmuCli` actually parses), a display label, whether it is one of
/// the two an external debugger integration elsewhere in this workspace can
/// debug, and whether it is already installed - so a caller can show a
/// "needs installing" hint before spending the time to fetch it.
pub struct EmulatorListEntry {
    pub id: String,
    pub label: &'static str,
    pub debuggable: bool,
    pub installed: bool,
    /// The exact string that debugger integration's own launch-time
    /// `emulator` property wants - a *different* naming scheme from `id`
    /// above (this crate's own `--emulator` flag), so a caller driving that
    /// integration directly (an editor's debug launch) needs this instead
    /// of `id`. `None` for every non-`debuggable` entry, since that
    /// integration has no name for those at all.
    pub debugger_launch_id: Option<&'static str>
}

/// Every emulator this crate knows how to run, for an editor integration to
/// list (e.g. a "run/debug with..." picker) - see [`EmulatorListEntry`].
///
/// `debuggable` here means "an external debugger integration elsewhere in
/// this workspace can debug it" - 1984js and AMSpiriT Lite, the same set
/// that integration's own launch path checks against. This crate's own CLI
/// has no notion of a debug launch at all: `run --emulator 1984js` always
/// serves the plain page (see [`Dispatch::of`]).
pub fn list_emulators() -> Vec<EmulatorListEntry> {
    fn id(value: Emu) -> String {
        value
            .to_possible_value()
            .expect("every Emu variant has a possible value")
            .get_name()
            .to_string()
    }

    vec![
        EmulatorListEntry {
            id: id(Emu::Ace),
            label: "ACE-DL",
            debuggable: false,
            debugger_launch_id: None,
            installed: Emulator::Ace(Default::default())
                .configuration::<()>()
                .is_cached()
        },
        EmulatorListEntry {
            id: id(Emu::Bemu),
            label: "bemu",
            debuggable: true,
            debugger_launch_id: Some("bemu"),
            installed: Emulator::Bemu(Default::default())
                .configuration::<()>()
                .is_cached()
        },
        EmulatorListEntry {
            id: id(Emu::Amspirit),
            label: "AMSpiriT",
            debuggable: false,
            debugger_launch_id: None,
            installed: Emulator::Amspirit(Default::default())
                .configuration::<()>()
                .is_cached()
        },
        EmulatorListEntry {
            id: id(Emu::Amspiritlite),
            label: "AMSpiriT Lite",
            debuggable: true,
            debugger_launch_id: Some("amspiritlite"),
            installed: Emulator::AmspiritLite(Default::default())
                .configuration::<()>()
                .is_cached()
        },
        EmulatorListEntry {
            id: id(Emu::Winape),
            label: "WinAPE",
            debuggable: false,
            debugger_launch_id: None,
            installed: Emulator::Winape(Default::default())
                .configuration::<()>()
                .is_cached()
        },
        EmulatorListEntry {
            id: id(Emu::Cpcec),
            label: "CPCEC",
            debuggable: false,
            debugger_launch_id: None,
            installed: Emulator::Cpcec(Default::default())
                .configuration::<()>()
                .is_cached()
        },
        EmulatorListEntry {
            id: id(Emu::Sugarbox),
            label: "SugarBox v2",
            debuggable: false,
            debugger_launch_id: None,
            installed: Emulator::SugarBoxV2(Default::default())
                .configuration::<()>()
                .is_cached()
        },
        EmulatorListEntry {
            id: id(Emu::Cpcemupower),
            label: "CPCEmuPower",
            debuggable: false,
            debugger_launch_id: None,
            installed: Emulator::CpcEmuPower(Default::default())
                .configuration::<()>()
                .is_cached()
        },
        EmulatorListEntry {
            id: id(Emu::Cpcemu),
            label: "CPCEmu",
            debuggable: false,
            debugger_launch_id: None,
            installed: Emulator::CpcEmu(Default::default())
                .configuration::<()>()
                .is_cached()
        },
        EmulatorListEntry {
            id: id(Emu::Caprice),
            label: "CaPriCe Forever",
            debuggable: false,
            debugger_launch_id: None,
            installed: Emulator::CapriceForever(Default::default())
                .configuration::<()>()
                .is_cached()
        },
        EmulatorListEntry {
            id: id(Emu::Cadence),
            label: "Cadence",
            debuggable: false,
            debugger_launch_id: None,
            installed: Emulator::Cadence(Default::default())
                .configuration::<()>()
                .is_cached()
        },
        EmulatorListEntry {
            id: id(Emu::Cpcse),
            label: "CPCSyntaxError",
            debuggable: false,
            debugger_launch_id: None,
            installed: Emulator::CpcSyntaxError(Default::default())
                .configuration::<()>()
                .is_cached()
        },
        EmulatorListEntry {
            id: id(Emu::Koncepcja),
            label: "konCePCja",
            debuggable: false,
            debugger_launch_id: None,
            installed: Emulator::Koncepcja(Default::default())
                .configuration::<()>()
                .is_cached()
        },
        EmulatorListEntry {
            id: id(Emu::Drawncpc),
            label: "DrawnCPC",
            debuggable: false,
            debugger_launch_id: None,
            installed: Emulator::DrawnCpc(Default::default())
                .configuration::<()>()
                .is_cached()
        },
        EmulatorListEntry {
            id: id(Emu::Tuxape),
            label: "TuxAPE",
            debuggable: false,
            debugger_launch_id: None,
            installed: Emulator::TuxApe(Default::default())
                .configuration::<()>()
                .is_cached()
        },
        EmulatorListEntry {
            id: id(Emu::Emulator1984),
            label: "1984 (native)",
            debuggable: false,
            debugger_launch_id: None,
            installed: Emulator::Emulator1984(Default::default())
                .configuration::<()>()
                .is_cached()
        },
        EmulatorListEntry {
            id: id(Emu::Emulator1984Js),
            label: "1984js (browser)",
            debuggable: true,
            debugger_launch_id: Some("1984js"),
            installed: crate::web::js1984::is_installed()
        },
        EmulatorListEntry {
            id: id(Emu::Rvm),
            label: "Retro Virtual Machine",
            debuggable: false,
            debugger_launch_id: None,
            installed: Emulator::RetroVm(Default::default())
                .configuration::<()>()
                .is_cached()
        },
    ]
}

use clap::Args;

#[derive(Args, Clone, Debug)]
pub struct OrgamsCli {
    /// lists test values
    #[arg(short, long, help = "Filename to assemble or edit", aliases = &["source", "input"])]
    src: String,

    #[arg(
        short,
        long,
        help = "Filename to save after assembling. By default use the one provided by orgams"
        , aliases = &["destination", "tgt", "target", "ouput"])]
    dst: Option<String>,

    #[arg(
            long,
            action = ArgAction::SetTrue,
            requires = "dst",
            help = "Convert a Z80 source file into an ascii orgams file",
            aliases = &["basm2o"],
            group = "convert"
        )]
    basm2orgamsa: bool,

    #[arg(
        long,
        action = ArgAction::SetTrue,
        requires = "dst",
        help = "Convert an ASCII-compatible orgams file  into a binary orgams file",
        aliases = &["a2o"],
        group = "convert"
    )]
    orgamsa2orgamsb: bool,

    #[arg(
        long,
        action = ArgAction::SetTrue,
        requires = "dst",
        help = "Convert a binary orgams file into an ASCII-compatible orgams file",
        aliases = &["o2a"],
        group = "convert"
    )]
    orgamsb2orgamsa: bool,

    #[arg(
            short,
            long,
            action = ArgAction::SetTrue,
            alias = "monogams",
            conflicts_with_all = ["dst", "jump"],
            help = "Launch the editor in an emulator"
        )]
    edit: bool,

    #[arg(
            short,
            long,
            action = ArgAction::SetTrue,
            conflicts_with_all = ["dst", "edit"],
            help="Jump on the program instead of saving it")]
    jump: bool
}

#[derive(Subcommand, Clone, Debug)]
pub enum Commands {
    /// Assemble or interactively edit a file with the Orgams editor,
    /// running inside the emulator.
    #[cfg(feature = "screenshot")]
    Orgams(OrgamsCli),

    /// Launch the emulator and keep its window open afterwards (implies
    /// --keepemulator), optionally typing --text into it once it's ready.
    Run {
        #[arg(short, long, help = "Simple text to type")]
        text: Option<String>
    }
}

pub const EMUCTRL_CMD: &str = "cpc";

/// Serve the web emulator and hold the process open.
///
/// Separate from `start_emulator` because nothing is shared: there is no
/// process, no window to find, no argv translation - just files on a loopback
/// port and the snapshot the user named. This always serves the plain page:
/// an external debugger integration elsewhere in this workspace installs and
/// serves its own, separately patched, copy when it needs one to attach to.
fn serve_web_emulator<E: EventObserver>(conf: &EmulatorConf, o: &E) -> Result<(), String> {
    let snapshot = match conf.snapshot.as_ref() {
        Some(path) => Some(fs_err::read(path).map_err(|e| format!("cannot read {path}: {e}"))?),
        None => None
    };

    let root = crate::web::js1984::install()?;
    let server = crate::web::serve(&root, snapshot)
        .map_err(|e| format!("cannot serve the emulator: {e}"))?;
    let url = server.plain_url();

    o.emit_stdout(&format!("1984js is serving at {url}\n"));
    if let Err(problem) = webbrowser::open(&url) {
        o.emit_stderr(&format!("could not open a browser: {problem}\n"));
    }
    o.emit_stdout("Press Ctrl-C to stop.\n");
    loop {
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

pub struct EmulatorFacadeRunner<E: EventObserver> {
    command: Command,
    _phantom: PhantomData<E>
}

impl<E: EventObserver> Default for EmulatorFacadeRunner<E> {
    fn default() -> Self {
        Self {
            command: EmuCli::command(),
            _phantom: Default::default()
        }
    }
}

impl<E: EventObserver + Clone + 'static> Runner for EmulatorFacadeRunner<E> {
    type EventObserver = E;

    fn inner_run<S: AsRef<str>>(&self, itr: &[S], o: &E) -> Result<(), String> {
        let mut itr = itr.iter().map(|s| s.as_ref()).collect_vec();
        itr.insert(0, EMUCTRL_CMD);
        let cli = EmuCli::try_parse_from(itr).map_err(|e| e.to_string())?;

        handle_arguments(cli, o)
    }

    fn get_command(&self) -> &str {
        EMUCTRL_CMD
    }
}

impl<E: EventObserver + Clone + 'static> RunnerWithClap for EmulatorFacadeRunner<E> {
    fn get_clap_command(&self) -> &clap::Command {
        &self.command
    }
}

/// What a command line asks for, decided before anything is installed, served
/// or spawned.
///
/// Pulled out of `handle_arguments` because it is the whole of a bug worth a
/// test: `run --emulator 1984js` used to fall past this decision into the
/// emulator table, whose `Emulator1984Js` entry quietly handed back the
/// *desktop* 1984. It started the native emulator and said nothing about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatch {
    /// Serve 1984js on loopback rather than spawning it as a process.
    ServeWeb,
    /// Install and spawn a desktop emulator.
    Native
}

impl Dispatch {
    pub fn of(emulator: Emu) -> Self {
        if matches!(emulator, Emu::Emulator1984Js) {
            Self::ServeWeb
        }
        else {
            Self::Native
        }
    }
}

/// Resolves an `--emulator` choice into the `Emulator` it spawns - factored
/// out of `handle_arguments`'s own match so `run_csl_file` can reuse it
/// without duplicating the arm list. `Emulator1984Js` has no `Emulator`
/// variant (it is served on loopback, never spawned as a process - see
/// `Dispatch::of`), so it is the one choice this returns `Err` for.
fn emulator_from_choice(choice: Emu) -> Result<Emulator, String> {
    Ok(match choice {
        Emu::Ace => Emulator::Ace(Default::default()),
        Emu::Bemu => Emulator::Bemu(Default::default()),
        Emu::Winape => Emulator::Winape(Default::default()),
        Emu::Cpcec => Emulator::Cpcec(Default::default()),
        Emu::Caprice => Emulator::CapriceForever(Default::default()),
        Emu::Amspirit => Emulator::Amspirit(Default::default()),
        Emu::Amspiritlite => Emulator::AmspiritLite(Default::default()),
        Emu::Sugarbox => Emulator::SugarBoxV2(Default::default()),
        Emu::Cpcemupower => Emulator::CpcEmuPower(Default::default()),
        Emu::Cpcemu => Emulator::CpcEmu(Default::default()),
        Emu::Cadence => Emulator::Cadence(Default::default()),
        Emu::Cpcse => Emulator::CpcSyntaxError(Default::default()),
        Emu::Koncepcja => Emulator::Koncepcja(Default::default()),
        Emu::Drawncpc => Emulator::DrawnCpc(Default::default()),
        Emu::Tuxape => Emulator::TuxApe(Default::default()),
        Emu::Emulator1984 => Emulator::Emulator1984(Default::default()),
        Emu::Emulator1984Js => {
            return Err(
                "1984js is served in a browser, not spawned as a process - it cannot run a CSL \
                 file this way."
                    .to_string()
            );
        },
        Emu::Rvm => Emulator::RetroVm(Default::default())
    })
}

/// Runs a `.csl` file against `cli.emulator` - the `--csl` entry point,
/// independent of `handle_arguments`'s main flow (no Ace ROM/albireo setup,
/// no HFE conversion - a CSL script's own `disk_insert`/`snapshot_load` are
/// the only media it can express anyway).
///
/// Emulators natively accepting CSL (`Emulator::accept_csl`) get the file
/// passed straight through as `--csl=<path>`, bypassing
/// `EmulatorConf::args_for_emu`'s synthesis-from-scalar-fields path
/// entirely - the user's own file is what runs, not a reconstruction of it.
/// Every other emulator is driven through `csl_interpreter`: leading
/// disk/snapshot instructions become launch arguments, then
/// `key_output`/`key_from_file`/`wait*` are replayed live via the same
/// `Robot`/enigo layer `Commands::Run`'s `--text` already uses. See
/// `csl_interpreter`'s own doc comment for what's deliberately left
/// unsupported.
fn run_csl_file<E: EventObserver + Clone + 'static>(
    cli: &EmuCli,
    csl_path: &Utf8Path,
    o: &E
) -> Result<(), String> {
    let source =
        fs_err::read_to_string(csl_path).map_err(|e| format!("Could not read {csl_path}: {e}"))?;
    let script = cpclib_csl::parse_csl_with_rich_errors(&source, Some(csl_path.to_string()))
        .map_err(|e| e.to_string())?;

    // Every native-CSL-capable emulator launches with its own install
    // directory as its working directory (see `crate::runner::exec`'s
    // `RunInDir::AppDir`), not this file's location - a relative
    // `disk_insert`/`snapshot_load`/etc. path in the script means "next to
    // this script", so it must be made absolute *before* the script ever
    // reaches an emulator (native: re-serialized below; non-native:
    // folded into `EmulatorConf` further down) - otherwise a perfectly
    // ordinary, portable CSL script (real Shaker-authored ones routinely
    // look exactly like this) fails with "unable to find the dsk".
    //
    // `--csl-base-dir` overrides this when `csl_path` is itself a temp
    // copy living somewhere unrelated to the script's *real* location
    // (e.g. an editor's "unsaved changes" copy) - see that flag's own
    // help text and `cpclib_bndbuild::pipeline::csl_run`'s doc comment.
    let base_dir = cli
        .csl_base_dir
        .as_deref()
        .or_else(|| csl_path.parent())
        .unwrap_or_else(|| Utf8Path::new("."));
    let script = crate::csl_interpreter::resolve_relative_paths(&script, base_dir);

    let emu = emulator_from_choice(cli.emulator)?;

    {
        let conf = emu.configuration();
        if !conf.is_cached() {
            conf.install(o)?;
        }
    }

    if emu.accept_csl() {
        let rewritten_path = write_csl_script_to_temp_file(&script)?;
        let csl_arg = emu.wine_compatible_fname(&rewritten_path)?;
        let args = native_csl_args(&emu, &csl_arg);
        if cli.background {
            let (emu, args, transparent, o_owned) = (emu.clone(), args, cli.transparent, o.clone());
            std::thread::spawn(move || {
                spawn_emulator_with_args(&emu, transparent, &args, &o_owned)
            });
            return Ok(());
        }
        return spawn_emulator_with_args(&emu, cli.transparent, &args, o);
    }

    // Non-native: fold leading config into a fresh EmulatorConf (drive_a/
    // drive_b/memory/crtc still honor whatever the CLI itself was also
    // given, same as the main flow - a CSL script's own leading
    // disk_insert/snapshot_load additionally override those, since the
    // script is what the user actually asked to run).
    let (leading, live) = crate::csl_interpreter::split_leading_and_live(&script);
    let base_conf = EmulatorConf::builder()
        .transparent(cli.transparent)
        .maybe_drive_a(cli.drive_a.clone().map(Into::into))
        .maybe_drive_b(cli.drive_b.clone().map(Into::into))
        .maybe_crtc(cli.crtc)
        .maybe_snapshot(cli.snapshot.clone().map(Into::into))
        .debug_files(cli.debug.clone())
        .maybe_memory(cli.memory.clone().map(|v| v.parse::<u32>().unwrap()))
        .break_on_bad_hbl(cli.break_on_bad_hbl)
        .break_on_bad_vbl(cli.break_on_bad_vbl)
        .build();
    let conf = crate::csl_interpreter::fold_leading_instructions(&leading, base_conf);

    let (t_emu, conf_thread, o_thread) = (emu.clone(), conf.clone(), o.clone());
    let emu_thread = std::thread::spawn(move || start_emulator(&t_emu, &conf_thread, &o_thread));

    // A script with nothing left to replay live (every instruction folded
    // into `conf` above - a bare `disk_insert`/`snapshot_load` script with
    // no `key_output`/`wait*` is a real, common case) needs no window at
    // all: skip the settle-time sleep and the window search, since both
    // exist solely to prepare for the typing loop below.
    if !live.is_empty() {
        std::thread::sleep(Duration::from_secs(3));

        let window = get_emulator_window(&emu, &conf, o);
        if window.is_none() {
            o.emit_stderr(&format!(
                "No emulator window found for '{}' - live CSL instructions (key_output/wait*) will \
                 not be replayed.\n",
                emu.get_command()
            ));
        }
        else {
            let enigo_settings = {
                let mut settings = Settings {
                    linux_delay: 1000 / 10,
                    ..Default::default()
                };
                if let Some(EmuWindow::Xvfb(display, _)) = &window {
                    settings.x11_display = Some(format!(":{display}"));
                }
                settings
            };
            let enigo = Enigo::new(&enigo_settings).map_err(|e| e.to_string())?;
            let events = enigo.into();
            let mut robot = Robot::new(&emu, window, events);

            for step in crate::csl_interpreter::plan_live_steps(&live) {
                match step {
                    crate::csl_interpreter::CslLiveStep::TypeText(text) => {
                        robot.handle_raw_text(text)
                    },
                    crate::csl_interpreter::CslLiveStep::Sleep(d) => std::thread::sleep(d),
                    crate::csl_interpreter::CslLiveStep::Unsupported(msg) => {
                        o.emit_stdout(&format!("CSL: skipped unsupported live step - {msg}\n"));
                    }
                }
            }

            if !cli.keepemulator {
                robot.close();
            }
        }
    }

    if cli.background {
        return Ok(());
    }
    emu_thread
        .join()
        .unwrap_or_else(|_| Err("emulator thread panicked".to_string()))
}

pub fn handle_arguments<E: EventObserver + Clone + 'static>(
    mut cli: EmuCli,
    o: &E
) -> Result<(), String> {
    if cli.clear_cache {
        clear_base_cache_folder().map_err(|e| format!("Unable to clear the cache folder. {e}"))?;
    }

    if let Some(csl_path) = cli.csl.clone() {
        return run_csl_file(&cli, &csl_path, o);
    }

    // Running the `orgams` subcommand obviously implies wanting the Orgams
    // (and its required Unidos) ROM active - making the user also spell out
    // `--enable-rom orgams --enable-rom unidos` on top of the subcommand's
    // own name would be pure friction. Only fills in what the user didn't
    // already decide themselves: an explicit `--enable-rom`/`--disable-rom`
    // for either still wins, same as everywhere else `enable_rom` is
    // consulted below.
    #[cfg(feature = "screenshot")]
    if matches!(cli.command, Commands::Orgams(_)) {
        for rom in [AmstradRom::Orgams, AmstradRom::Unidos] {
            if !cli.disable_rom.contains(&rom) && !cli.enable_rom.contains(&rom) {
                cli.enable_rom.push(rom);
            }
        }
    }

    // Ace's own Orgams ROM provisioning (below) is a side channel - it
    // writes straight into `ace_conf`, a file the Ace process reads
    // independently at startup, so it needs no `EmulatorConf` involvement
    // at all. Every other emulator that can provision ROMs (native 1984's
    // `--rom-slot=`, CPCEC's profile `highXX=`, WinAPE's `[ROMS]
    // Upper(N)=`) only ever gets them through `args_for_emu`'s own
    // `roms_configuration` handling, so it has to be threaded through here
    // instead - scoped to just those three, so every other emulator's
    // `--enable-rom` handling (or lack of it) is completely unchanged.
    let slotted_rom_emu = matches!(
        cli.emulator,
        Emu::Emulator1984 | Emu::Cpcec | Emu::Winape | Emu::Bemu
    );
    // CPCEC shares `EmulatorConf.memory` with the same 576KB-for-Orgams
    // reasoning as native 1984 (both turn it into a real launch arg below);
    // WinAPE's own RAM setting lives in its persistent INI instead, out of
    // scope here.
    let memory_bump_emu = matches!(cli.emulator, Emu::Emulator1984 | Emu::Cpcec | Emu::Bemu);
    let orgams_requested = slotted_rom_emu && cli.enable_rom.contains(&AmstradRom::Orgams);
    let builder = EmulatorConf::builder()
        .transparent(cli.transparent)
        .maybe_drive_a(cli.drive_a.clone().map(|a| a.into()))
        .maybe_drive_b(cli.drive_b.clone().map(|a| a.into()))
        .maybe_crtc(cli.crtc)
        .maybe_snapshot(cli.snapshot.clone().map(|a| a.into()))
        .maybe_albireo(if cli.emulator == Emu::Bemu {
            cli.albireo.clone().map(|a| a.into())
        }
        else {
            None
        })
        .debug_files(cli.debug.clone())
        .maybe_auto_run(cli.auto_run_file.clone())
        .maybe_auto_type(cli.auto_type_file.clone())
        .maybe_memory(
            cli.memory
                .clone()
                .map(|v| v.parse::<u32>().unwrap())
                .or_else(|| {
                    // Same 576KB bump Ace's own provisioning applies below, for the
                    // same reason - Orgams needs more than the default 64K.
                    (memory_bump_emu && orgams_requested).then_some(576)
                })
        )
        .break_on_bad_hbl(cli.break_on_bad_hbl)
        .break_on_bad_vbl(cli.break_on_bad_vbl)
        .roms_configuration(if slotted_rom_emu {
            cli.enable_rom.iter().copied().collect()
        }
        else {
            Default::default()
        });
    let conf = builder.build();

    // Answered before anything native happens: a web emulator is *served*, not
    // spawned, and falling through would install and start the desktop 1984 as
    // well.
    match Dispatch::of(cli.emulator) {
        Dispatch::ServeWeb => {
            return serve_web_emulator(&conf, o);
        },
        Dispatch::Native => {}
    }

    // Guaranteed not `Emulator1984Js` here: `Dispatch::of` above already
    // served it before anything native is reached.
    let emu = emulator_from_choice(cli.emulator)
        .expect("1984js is served above, never reaches emulator_from_choice");

    {
        // ensure emulator is installed to properly handle its setup
        let conf = emu.configuration();
        if !conf.is_cached() {
            conf.install(o)?;
        }
    }

    // setup emulator
    // todo standardize that to shorten code and avoid copy paste
    if cli.emulator == Emu::Ace {
        // copy the non standard roms and configure the emu (at least ace)
        let ace_conf_path = emu.ace_version().unwrap().config_file(); // todo get it programmatically
        let mut ace_conf = AceConfig::open_or_default(&ace_conf_path);
        ace_conf.sanitize();

        ace_conf.remove_cartridge();
        ace_conf.select_crtc(cli.crtc.unwrap_or_default());
        ace_conf.set_bool("BVBLBREAK", cli.break_on_bad_vbl);
        ace_conf.set_bool("BHBLBREAK", cli.break_on_bad_hbl);

        if let Some(mem) = &cli.memory {
            ace_conf.set("RAM", mem);
        }
        else {
            ace_conf.set("RAM", 128);
        }

        // Ensure system is French. TODO handle that properly for foreign partners !
        ace_conf.set(
            "OS",
            emu.configuration::<E>()
                .cache_folder()
                .join("private/firmware/OS6128_FR.rom") // TODO handle different languages and versions (at least 6128 vs 464
        );
        ace_conf.set("KTRANS", 1);
        ace_conf.set("KGTRANS", 1);

        // (rom filename, ACE slot number, optional plugin flag it also enables)
        type RomFile = (&'static str, usize, Option<AceConfigFlag>);
        let extra_roms: &[(AmstradRom, &[RomFile])] = &[
            (
                AmstradRom::Unidos,
                &[
                    ("unidos.rom", 7, None),
                    ("nova.rom", 8, Some(AceConfigFlag::PluginNova)),
                    ("albireo.rom", 9, Some(AceConfigFlag::PluginAlbireo1)),
                    ("parados12.fixedanyslot.fixedname.quiet.rom", 10, None)
                ]
            ),
            // the 4 ROMs of the current Orgams (7.x): the |ORG... commands used by Ayane's tools do not exist in the
            // 6.15 of `Orgams_FF240128.e0f` ("Unknown command")
            (
                AmstradRom::Orgams,
                &[
                    ("BRICBRAC.ROM", 12, None),
                    ("MONOGAMS.ROM", 13, None),
                    ("ORGEXT.ROM", 14, None),
                    ("ORGAMS.ROM", 15, None)
                ]
            )
        ];

        // ensure we force unidos rom when using alibreo
        if cli.albireo.is_some() {
            if cli.disable_rom.contains(&AmstradRom::Unidos) {
                return Err(
                    "You cannot disable Unidos when using Albireo as it is required".to_string()
                );
            }
            else if !cli.enable_rom.contains(&AmstradRom::Unidos) {
                cli.enable_rom.push(AmstradRom::Unidos);
            }
        }

        // for fname in EmbeddedRoms::iter() {
        // println!("{fname}");
        // }
        for (kind, roms) in extra_roms {
            let remove = cli.disable_rom.contains(kind);
            let install = cli.enable_rom.contains(kind);

            if remove && install {
                return Err(format!(
                    "You cannot both enable and disable the same ROM {kind:?}. Make a choice between --enable-rom and --disable-rom"
                ));
            }

            // a minimum ammount of memory is required
            if !remove && kind == &AmstradRom::Orgams && cli.memory.is_none() {
                ace_conf.set("RAM", 576);
            }

            for (rom, slot, plugin) in roms.iter() {
                let dst = emu.roms_folder().join(rom);
                let exists = dst.exists();

                if !exists && install {
                    let src = format!("roms://{rom}");
                    o.emit_stdout(&format!("Install {src} in {dst}\n"));
                    let data =
                        EmbeddedRoms::get(&src).unwrap_or_else(|| panic!("{src} not embedded"));
                    fs_err::write(&dst, data.data).unwrap();
                }
                else if exists && remove {
                    fs_err::remove_file(&dst).unwrap();
                }

                let key = format!("ROM{slot}");
                if remove {
                    ace_conf.remove(&key);
                }
                else if install {
                    ace_conf.set(key, dst.to_string());
                    if let Some(plugin) = plugin {
                        ace_conf.enable(*plugin);
                    }
                }
            }
        }
        ace_conf.save().unwrap();
    }

    let albireo_backup_and_original = {
        if emu.is_ace() {
            let emu_folder = emu.albireo_folder();
            let backup_folder = emu_folder
                .parent()
                .unwrap()
                .join(emu_folder.file_name().unwrap().to_owned() + ".bak");

            if backup_folder.exists() {
                fs_err::remove_dir_all(&backup_folder).unwrap();
            }

            if emu_folder.exists() {
                fs_err::rename(&emu_folder, &backup_folder).map_err(|e| e.to_string())?;
            }

            Some((backup_folder, emu_folder))
        }
        else {
            None
        }
    };

    if emu.is_ace() {
        #[allow(unused_variables)]
        let emu_folder = emu.albireo_folder();

        if let Some(albireo) = &cli.albireo {
            #[cfg(unix)]
            {
                let (_backup_folder, emu_folder) = albireo_backup_and_original.as_ref().unwrap();

                std::os::unix::fs::symlink(
                    std::path::absolute(albireo).unwrap(),
                    std::path::absolute(emu_folder).unwrap()
                )
                .unwrap();
            }

            #[cfg(windows)]
            {
                let option = fs_extra::dir::CopyOptions::new()
                    .copy_inside(true)
                    .overwrite(true)
                    .skip_exist(false)
                    .content_only(true);
                fs_extra::dir::copy(albireo, &emu_folder, &option).unwrap();
            }
        }
    }

    // I had issues with symlinks on windows. no time to search why
    #[cfg(windows)]
    if let Some(albireo) = &cli.albireo {
        let option = fs_extra::dir::CopyOptions::new()
            .copy_inside(true)
            .overwrite(true)
            .skip_exist(false)
            .content_only(true);
        let emu_folder = emu.albireo_folder();
        if emu_folder.exists() {
            fs_err::remove_dir_all(&emu_folder).unwrap();
        }
        fs_extra::dir::copy(albireo, &emu_folder, &option).unwrap();
    }

    let t_emu = emu.clone();
    let conf_thread = conf.clone();
    // Clone the observer so the emulator thread writes its stdout/stderr in real-time
    // through the same observer as the rest of the task.
    let o_for_emu = o.clone();
    let emu_thread = if cli.background {
        // Fire and forget: spawn without joining; emulator output still forwarded live.
        std::thread::spawn(move || {
            let _ = start_emulator(&t_emu, &conf_thread, &o_for_emu);
        });
        None
    }
    else {
        let handle = std::thread::spawn(move || start_emulator(&t_emu, &conf_thread, &o_for_emu));
        Some(handle)
    };

    // This sleep exists to give the emulator's window time to actually
    // appear before the code below goes looking for it with
    // `get_emulator_window` - it is dead time otherwise. Only `Orgams` and
    // `Run` with `--text` ever call `get_emulator_window`; a plain
    // `run --background` (by far the most common shape - every editor
    // "Run in emulator"/"Debug" integration launches exactly this) needs no
    // window at all and used to pay this tax unconditionally regardless of
    // `--background` or whether `--text` was even given, turning every such
    // launch into a flat 3-5 extra real seconds for nothing. `get_emulator_
    // window`'s own retry loop (`get_emulator_window_xcap`, up to ~6s on its
    // own) already tolerates the window not being up yet on its first poll,
    // so skipping this upfront wait when it is not needed costs nothing when
    // it *is* needed elsewhere - just a couple of extra poll iterations.
    let needs_window_settle_time = match &cli.command {
        #[cfg(feature = "screenshot")]
        Commands::Orgams(_) => true,
        Commands::Run { text } => text.is_some()
    };
    if needs_window_settle_time {
        if cli.albireo.is_some() {
            std::thread::sleep(Duration::from_secs(5));
        }
        else {
            std::thread::sleep(Duration::from_secs(3));
        }
    }

    let res = match cli.command {
        #[cfg(feature = "screenshot")]
        Commands::Orgams(OrgamsCli {
            src,
            dst,
            jump,
            edit,
            basm2orgamsa,
            orgamsa2orgamsb,
            orgamsb2orgamsa
        }) => {
            let window = find_window_to_drive(&emu, &conf, o)?;
            let enigo_settings = {
                let mut settings = Settings {
                    linux_delay: 1000 / 10,
                    ..Default::default()
                };
                if let Some(EmuWindow::Xvfb(display, _)) = &window {
                    // The X11 DISPLAY convention is `:N` (see the identical
                    // `std::env::set_var("DISPLAY", ...)` call above) - a
                    // second, colon-less assignment used to immediately
                    // overwrite this with a value X11 wouldn't recognize.
                    settings.x11_display = Some(format!(":{display}"));
                }
                settings
            };
            let enigo = Enigo::new(&enigo_settings).unwrap();
            let events = enigo.into();
            let mut robot = Robot::new(&emu, window, events);

            #[cfg(windows)]
            std::thread::sleep(Duration::from_millis(1000 * 3));

            let res = if basm2orgamsa {
                if let Some(albi) = &cli.albireo {
                    let src = Utf8Path::new(albi).join(src);
                    let dst = dst.as_ref().unwrap();
                    cpclib_asm::orgams::convert_from_to(src, dst).map_err(|e| e.to_string())
                }
                else {
                    unimplemented!("Need to code the necessary conversion stuff from disc")
                }
            }
            else if (jump || edit) && !cli.keepemulator {
                robot.close();
                Err("You must request to keep the emulator open with -k".to_string())
            }
            else {
                let action = if orgamsa2orgamsb {
                    OrgamsRobotAction::new_save_sources(&src, dst.as_ref().unwrap())?
                }
                else if orgamsb2orgamsa {
                    OrgamsRobotAction::new_export_sources(&src, dst.as_ref().unwrap())?
                }
                else if edit {
                    OrgamsRobotAction::new_edit(&src)
                }
                else if jump {
                    OrgamsRobotAction::new_jump(&src)
                }
                else {
                    OrgamsRobotAction::new_save_binary(&src, dst.as_deref())
                };

                robot.handle_orgams(cli.drive_a.as_deref(), cli.albireo.as_deref(), action, o)
            };

            if !cli.keepemulator {
                robot.close();
            }

            res
        },

        Commands::Run { text } => {
            cli.keepemulator = true;

            if let Some(text) = text {
                let window = find_window_to_drive(&emu, &conf, o)?;
                let enigo_settings = {
                    let mut settings = Settings {
                        linux_delay: 1000 / 10,
                        ..Default::default()
                    };
                    if let Some(EmuWindow::Xvfb(display, _)) = &window {
                        // See the identical fix's comment in the other
                        // enigo_settings block above.
                        settings.x11_display = Some(format!(":{display}"));
                    }
                    settings
                };
                let enigo = Enigo::new(&enigo_settings).unwrap();
                let events = enigo.into();
                let mut robot = Robot::new(&emu, window, events);
                robot.handle_raw_text(text);
            }

            Ok(())
        }
    };

    #[allow(unused_variables)]
    if let Some((backup_folder, emu_folder)) = albireo_backup_and_original {
        if cli.keepemulator {
            o.emit_stderr(
                "Albireo folder not cleaned automatically. you'll have to do it if necessary\n"
            );
        }
        else {
            #[cfg(windows)]
            {
                // need to copy back modifications
                let option = fs_extra::dir::CopyOptions::new()
                    .copy_inside(true)
                    .overwrite(true)
                    .skip_exist(false)
                    .content_only(true);
                let albireo = cli.albireo.as_ref().unwrap();
                fs_err::remove_dir_all(albireo).unwrap();
                fs_extra::dir::copy(&emu_folder, albireo, &option).unwrap();

                // restore previous
                if backup_folder.exists() {
                    fs_err::rename(&backup_folder, &emu_folder).map_err(|e| e.to_string())?;
                }
            }
        }
    }

    // For non-background tasks: block until the emulator window is closed.
    if let Some(handle) = emu_thread {
        let emu_result = handle
            .join()
            .unwrap_or_else(|_| Err("emulator thread panicked".to_string()));
        if let Err(e) = emu_result
            && res.is_ok()
        {
            return Err(e);
        }
    }

    res
}

#[cfg(test)]
mod tests {
    use cpclib_common::camino::{Utf8Path, Utf8PathBuf};

    use super::*;

    /// `--enable-rom orgams --enable-rom unidos` on native 1984 must turn
    /// into real `--rom-slot=N:PATH` launch args, matching `1984 --help`,
    /// with the embedded ROM images actually written to disk - no live
    /// process needed, `args_for_emu` is pure arg synthesis. Orgams needs
    /// all four of its own ROMs (confirmed live - a lone `ORGAMS.ROM`
    /// boots and its RSX is recognized, but it refuses to actually start,
    /// "Missing ROMs", until `ORGEXT`/`MONOGAMS`/`BRICBRAC` are present
    /// too), all placed in 1-15 (Orgams' own documented constraint on
    /// `ORGAMS.ROM`'s slot, satisfied here for every one of the four so
    /// `BRICBRAC`'s `|BURN` RSX - which needs 1-15 specifically - works
    /// too, not just the wider 1-127 the other three would tolerate).
    #[test]
    fn emulator1984_orgams_roms_become_rom_slot_args() {
        let emu = Emulator::Emulator1984(Default::default());
        let conf = EmulatorConf::builder()
            .transparent(false)
            .break_on_bad_hbl(false)
            .break_on_bad_vbl(false)
            .memory(576u32)
            .roms_configuration(HashSet::from([AmstradRom::Orgams, AmstradRom::Unidos]))
            .build();

        let roms_folder = emu.roms_folder();
        let rom_fnames = [
            "BRICBRAC.ROM",
            "MONOGAMS.ROM",
            "ORGEXT.ROM",
            "ORGAMS.ROM",
            "unidos.rom"
        ];
        let _cleanup = CleanUpEmulatorCacheOnDrop::new(
            rom_fnames.iter().map(|f| roms_folder.join(f)).collect()
        );

        let args = conf
            .args_for_emu(&emu, &cpclib_common::event::DiscardObserver)
            .expect("args");

        let unidos_path = roms_folder.join("unidos.rom");
        assert!(
            unidos_path.exists(),
            "unidos.rom must have been written to {roms_folder}"
        );
        assert!(
            args.contains(&format!("--rom-slot=6:{unidos_path}")),
            "expected a slot-6 rom-slot arg for Unidos, got {args:?}"
        );

        for (fname, slot) in [
            ("BRICBRAC.ROM", 12),
            ("MONOGAMS.ROM", 13),
            ("ORGEXT.ROM", 14),
            ("ORGAMS.ROM", 15)
        ] {
            let path = roms_folder.join(fname);
            assert!(
                path.exists(),
                "{fname} must have been written to {roms_folder}"
            );
            assert!(
                args.contains(&format!("--rom-slot={slot}:{path}")),
                "expected a slot-{slot} rom-slot arg for {fname}, got {args:?}"
            );
        }
        assert!(
            args.contains(&"--memory=576".to_owned()),
            "expected --memory=576, got {args:?}"
        );
    }

    /// `args_for_emu`'s ROM provisioning writes into each emulator's own
    /// real, shared install/cache directory (there is no test seam in
    /// `base_cache_folder()` to redirect that) - for CPCEC that is only
    /// ever new files nothing else could already be using, but for WinAPE
    /// it is a live edit of the user's own real, persistent `WinAPE.ini`.
    /// Deletes `paths` and restores `restore` to its original content (or
    /// removes it, if it did not exist yet) when dropped, panic or not, so
    /// running these tests can never leave real shared state behind.
    struct CleanUpEmulatorCacheOnDrop {
        paths: Vec<Utf8PathBuf>,
        restore: Option<(Utf8PathBuf, Option<String>)>,
        /// The folders these tests have to create because the emulator was
        /// never installed: left behind, even empty, they make the emulator
        /// look installed (a folder is all `is_cached` checks) and it would
        /// never be downloaded.
        created_folders: Vec<Utf8PathBuf>
    }

    impl CleanUpEmulatorCacheOnDrop {
        fn new(paths: Vec<Utf8PathBuf>) -> Self {
            // the highest folder above each path that does not exist yet
            let mut created_folders = Vec::new();
            for path in &paths {
                let mut highest_missing = None;
                for ancestor in path.ancestors().skip(1) {
                    if ancestor.as_str().is_empty() || ancestor.exists() {
                        break;
                    }
                    highest_missing = Some(ancestor.to_owned());
                }
                if let Some(folder) = highest_missing
                    && !created_folders.contains(&folder)
                {
                    created_folders.push(folder);
                }
            }
            Self {
                paths,
                restore: None,
                created_folders
            }
        }

        fn snapshotting(mut self, path: Utf8PathBuf) -> Self {
            let original = fs_err::read_to_string(&path).ok();
            self.restore = Some((path, original));
            self
        }
    }

    impl Drop for CleanUpEmulatorCacheOnDrop {
        fn drop(&mut self) {
            for path in &self.paths {
                let _ = fs_err::remove_file(path);
            }
            for folder in &self.created_folders {
                let _ = fs_err::remove_dir_all(folder);
            }
            if let Some((path, original)) = &self.restore {
                match original {
                    Some(content) => {
                        let _ = fs_err::write(path, content);
                    },
                    None => {
                        let _ = fs_err::remove_file(path);
                    }
                }
            }
        }
    }

    /// CPCEC's own "profile" mechanism (`highXX=filename`, hex slot,
    /// `filename` resolved relative to the profile's own directory - see
    /// `CPCEC.TXT`) must become a real, disposable `.ini` file passed as a
    /// plain positional arg, with the embedded ROM images written
    /// alongside it in the same folder so the relative names resolve.
    #[test]
    fn cpcec_orgams_roms_become_a_profile_ini() {
        let emu = Emulator::Cpcec(Default::default());
        let conf = EmulatorConf::builder()
            .transparent(false)
            .break_on_bad_hbl(false)
            .break_on_bad_vbl(false)
            .roms_configuration(HashSet::from([AmstradRom::Orgams, AmstradRom::Unidos]))
            .build();

        let roms_folder = emu.roms_folder();
        let profile_path = roms_folder.join("cpclib_orgams_profile.ini");
        let rom_fnames = [
            "BRICBRAC.ROM",
            "MONOGAMS.ROM",
            "ORGEXT.ROM",
            "ORGAMS.ROM",
            "unidos.rom"
        ];
        let _cleanup = CleanUpEmulatorCacheOnDrop::new(
            std::iter::once(profile_path.clone())
                .chain(rom_fnames.iter().map(|f| roms_folder.join(f)))
                .collect()
        );

        let args = conf
            .args_for_emu(&emu, &cpclib_common::event::DiscardObserver)
            .expect("args");

        assert!(
            args.contains(&profile_path.to_string()),
            "expected the profile .ini path as an arg, got {args:?}"
        );
        let profile =
            fs_err::read_to_string(&profile_path).expect("the profile .ini must have been written");

        for (fname, slot) in [
            ("BRICBRAC.ROM", "0C"),
            ("MONOGAMS.ROM", "0D"),
            ("ORGEXT.ROM", "0E"),
            ("ORGAMS.ROM", "0F"),
            ("unidos.rom", "06")
        ] {
            assert!(
                roms_folder.join(fname).exists(),
                "{fname} must have been written to {roms_folder}"
            );
            let line = format!("high{slot}={fname}\n");
            assert!(
                profile.contains(&line),
                "expected {line:?} in the profile, got {profile:?}"
            );
        }
    }

    /// WinAPE's own persistent `[ROMS]` section (`Upper(N)=name`, `.ROM`
    /// implied, resolved relative to the `ROM` subfolder - confirmed
    /// against a real `WinAPE.ini` already using `Upper(7)=ParaDOS 1-2+`
    /// for `ROM/ParaDOS 1-2+.ROM`) must get the same slots written into it,
    /// with the embedded ROM images placed in the `ROM` subfolder using
    /// that exact naming convention. `WinAPE.ini` is the user's own real,
    /// persistent config (already holding real settings, e.g. `Upper(7)=
    /// ParaDOS 1-2+`) - snapshotted and restored via
    /// `CleanUpEmulatorCacheOnDrop`, not left mutated by this test.
    #[test]
    fn winape_orgams_roms_become_ini_rom_entries() {
        let emu = Emulator::Winape(Default::default());
        let conf = EmulatorConf::builder()
            .transparent(false)
            .break_on_bad_hbl(false)
            .break_on_bad_vbl(false)
            .roms_configuration(HashSet::from([AmstradRom::Orgams, AmstradRom::Unidos]))
            .build();

        let roms_folder = emu.roms_folder();
        let ini_path = roms_folder.parent().unwrap().join("WinAPE.ini");
        let rom_fnames = [
            "BRICBRAC.ROM",
            "MONOGAMS.ROM",
            "ORGEXT.ROM",
            "ORGAMS.ROM",
            "unidos.ROM"
        ];
        let _cleanup = CleanUpEmulatorCacheOnDrop::new(
            rom_fnames.iter().map(|f| roms_folder.join(f)).collect()
        )
        .snapshotting(ini_path.clone());

        conf.args_for_emu(&emu, &cpclib_common::event::DiscardObserver)
            .expect("args");

        let ini = Ini::load_from_file(&ini_path).expect("WinAPE.ini must have been written");
        for (basename, slot) in [
            ("BRICBRAC", 12),
            ("MONOGAMS", 13),
            ("ORGEXT", 14),
            ("ORGAMS", 15),
            ("unidos", 6)
        ] {
            assert!(
                roms_folder.join(format!("{basename}.ROM")).exists(),
                "{basename}.ROM must have been written to {roms_folder}"
            );
            assert_eq!(
                ini.get_from(Some("ROMS"), &format!("Upper({slot})")),
                Some(basename),
                "expected Upper({slot})={basename} in WinAPE.ini"
            );
        }
    }

    /// The native 1984 robot bridge, live: launch, read memory, load a
    /// snapshot through a kill-and-respawn, confirm the reloaded memory
    /// matches it.
    #[cfg(all(feature = "screenshot", unix))]
    #[test]
    #[ignore = "launches a real native 1984 process"]
    fn the_native_1984_robot_works_end_to_end() {
        let Robot::Native1984(mut robot) = Native1984Robot::launch(Vec::new()).expect("launches")
        else {
            unreachable!("Native1984Robot::launch always returns Robot::Native1984")
        };

        // Give the process a moment to finish booting before the first
        // monitor command.
        std::thread::sleep(Duration::from_millis(500));

        let before = robot.read_memory(0, 8).expect("read_memory");
        assert_eq!(before.len(), 8);

        let snapshot = Utf8PathBuf::from_path_buf(
            std::fs::canonicalize(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../cpclib-basm/test.sna"
            ))
            .expect("test.sna must exist")
        )
        .unwrap();
        let expected_bytes = {
            let raw = std::fs::read(&snapshot).unwrap();
            raw[0x100..0x108].to_vec()
        };

        robot.load_snapshot(&snapshot).expect("load_snapshot");
        // Immediately, not after a wait: same reasoning as the 1984js test -
        // a live CPU starts altering its own low memory the instant it
        // resumes, so the read has to land before that, not after.
        let after = robot.read_memory(0, 8).expect("read_memory after load");
        assert_eq!(
            after, expected_bytes,
            "memory must carry the snapshot's own bytes right after loading it"
        );

        robot.close();
    }

    #[test]
    fn test_from_emulator_conf() {
        let conf = EmulatorConf {
            drive_a: Some(Utf8PathBuf::from("test.dsk")),
            drive_b: Some(Utf8PathBuf::from("data.dsk")),
            snapshot: Some(Utf8PathBuf::from("game.sna")),
            cartridge: None,
            auto_run: Some("DISC".to_string()),
            auto_type: None,
            memory: Some(512),
            crtc: Some(Crtc::One),
            roms_configuration: Default::default(),
            debug_files: Vec::new(),
            break_on_bad_vbl: false,
            break_on_bad_hbl: false,
            transparent: false,
            robot_api: false,
            albireo: None
        };

        let script = cpclib_csl::CslScript::from(conf);

        // Check that we have at least the expected instructions (may have more auto-generated ones)
        assert!(
            script.instructions().len() >= 8,
            "Expected at least 8 instructions, got {}",
            script.instructions().len()
        );

        // Verify DiskDir exists
        assert!(
            script
                .instructions()
                .iter()
                .any(|inst| matches!(inst, cpclib_csl::CslInstruction::DiskDir(_))),
            "Expected DiskDir instruction"
        );

        // Verify DiskInsert for drive A
        assert!(
            script.instructions().iter().any(|inst| {
                matches!(inst, cpclib_csl::CslInstruction::DiskInsert { drive, filename }
                    if *drive == cpclib_csl::Drive::A && filename == &Utf8PathBuf::from("test.dsk"))
            }),
            "Expected DiskInsert for drive A with test.dsk"
        );

        // Verify DiskInsert for drive B
        assert!(
            script.instructions().iter().any(|inst| {
                matches!(inst, cpclib_csl::CslInstruction::DiskInsert { drive, filename }
                    if *drive == cpclib_csl::Drive::B && filename == &Utf8PathBuf::from("data.dsk"))
            }),
            "Expected DiskInsert for drive B with data.dsk"
        );

        // Verify SnapshotDir exists
        assert!(
            script
                .instructions()
                .iter()
                .any(|inst| matches!(inst, cpclib_csl::CslInstruction::SnapshotDir(_))),
            "Expected SnapshotDir instruction"
        );

        // Verify SnapshotLoad
        assert!(
            script.instructions().iter().any(|inst| {
                matches!(inst, cpclib_csl::CslInstruction::SnapshotLoad(path)
                    if path == &Utf8PathBuf::from("game.sna"))
            }),
            "Expected SnapshotLoad with game.sna"
        );

        // Verify KeyOutput for auto_run
        assert!(
            script
                .instructions()
                .iter()
                .any(|inst| matches!(inst, cpclib_csl::CslInstruction::KeyOutput(_))),
            "Expected KeyOutput for auto_run"
        );

        // Verify MemoryExp
        assert!(
            script.instructions().iter().any(|inst| {
                matches!(inst, cpclib_csl::CslInstruction::MemoryExp(mem) 
                    if *mem == cpclib_csl::MemoryExpansion::Kb512DkTronics)
            }),
            "Expected MemoryExp with 512KB"
        );

        // Verify CrtcSelect
        assert!(
            script.instructions().iter().any(|inst| {
                matches!(inst, cpclib_csl::CslInstruction::CrtcSelect(crtc) 
                    if *crtc == cpclib_csl::CrtcModel::Type1)
            }),
            "Expected CrtcSelect with Type1"
        );
    }

    /// `run --emulator 1984js` serves the web emulator.
    ///
    /// It used to fall through to the emulator table and get the *desktop*
    /// 1984 instead - silently, because the substituting match arm carried a
    /// comment claiming this could not happen.
    #[test]
    fn asking_for_1984js_never_spawns_the_desktop_emulator() {
        assert_eq!(
            Dispatch::of(Emu::Emulator1984Js),
            Dispatch::ServeWeb,
            "1984js must be served, not spawned"
        );
    }

    /// Every other emulator is still spawned.
    #[test]
    fn other_emulators_are_still_spawned() {
        for emulator in [Emu::Ace, Emu::Winape, Emu::Cpcec, Emu::Emulator1984] {
            assert_eq!(Dispatch::of(emulator), Dispatch::Native, "{emulator:?}");
        }
    }

    #[test]
    fn csl_flag_parses_against_the_real_cli() {
        let args = ["cpc", "--csl", "script.csl", "--emulator", "winape", "run"];
        let cli = EmuCli::try_parse_from(args).unwrap();
        assert_eq!(cli.csl, Some(Utf8PathBuf::from("script.csl")));
    }

    #[test]
    fn csl_flag_conflicts_with_snapshot_and_drives() {
        let args = [
            "cpc",
            "--csl",
            "script.csl",
            "--snapshot",
            "game.sna",
            "run"
        ];
        assert!(
            EmuCli::try_parse_from(args).is_err(),
            "--csl and --snapshot must be mutually exclusive"
        );
    }

    #[test]
    fn csl_base_dir_flag_parses_alongside_csl_and_survives_a_space() {
        let args = [
            "cpc",
            "--csl",
            "script.csl",
            "--csl-base-dir",
            "MODULE A",
            "run"
        ];
        let cli = EmuCli::try_parse_from(args).unwrap();
        assert_eq!(cli.csl_base_dir, Some(Utf8PathBuf::from("MODULE A")));
    }

    #[test]
    fn csl_base_dir_flag_requires_csl() {
        let args = ["cpc", "--csl-base-dir", "somewhere", "run"];
        assert!(
            EmuCli::try_parse_from(args).is_err(),
            "--csl-base-dir without --csl should be rejected"
        );
    }

    #[test]
    fn native_csl_args_uses_the_flag_shape_each_emulator_actually_documents() {
        let path = Utf8PathBuf::from("/tmp/test.csl");

        // AMSpiriT: `--csl=<path>` as one argv element.
        assert_eq!(
            native_csl_args(&Emulator::Amspirit(Default::default()), &path),
            vec!["--csl=/tmp/test.csl".to_string()]
        );

        // SugarboxV2: `--csl <path>` as two argv elements (its own docs
        // show `-s, --csl <script>`, a space-separated value).
        assert_eq!(
            native_csl_args(&Emulator::SugarBoxV2(Default::default()), &path),
            vec!["--csl".to_string(), "/tmp/test.csl".to_string()]
        );
    }

    #[test]
    fn cpcsyntaxerror_loads_its_medium_and_types_the_run_command() {
        let emu = Emulator::CpcSyntaxError(Default::default());
        let conf = EmulatorConf::builder()
            .transparent(false)
            .break_on_bad_hbl(false)
            .break_on_bad_vbl(false)
            .drive_a("game.dsk".into())
            .auto_run("GAME".to_owned())
            .build();

        let args = conf
            .args_for_emu(&emu, &cpclib_common::event::DiscardObserver)
            .expect("args");

        assert_eq!(args.len(), 4, "{args:?}");
        assert_eq!(args[0], "--load");
        assert!(
            Utf8Path::new(&args[1]).is_absolute() && args[1].ends_with("game.dsk"),
            "it runs in its own folder, so the disc must be absolute: {args:?}"
        );
        assert_eq!(args[2], "--command");
        assert_eq!(args[3], "RUN\"GAME\\n");
    }

    #[test]
    fn koncepcja_takes_its_discs_in_order_and_types_the_run_command() {
        let emu = Emulator::Koncepcja(Default::default());
        let conf = EmulatorConf::builder()
            .transparent(false)
            .break_on_bad_hbl(false)
            .break_on_bad_vbl(false)
            .drive_a("a.dsk".into())
            .drive_b("b.dsk".into())
            .auto_run("GAME".to_owned())
            .build();

        let args = conf
            .args_for_emu(&emu, &cpclib_common::event::DiscardObserver)
            .expect("args");
        // macOS: its configuration file (the ROMs) comes first, `--cfg_file=` in its bundle
        let args = args
            .into_iter()
            .filter(|a| !a.starts_with("--cfg_file="))
            .collect::<Vec<_>>();

        assert_eq!(args.len(), 3, "{args:?}");
        assert!(args[0].ends_with("a.dsk"), "{args:?}");
        assert!(args[1].ends_with("b.dsk"), "{args:?}");
        assert_eq!(args[2], "--autocmd=RUN\"GAME");
        #[cfg(target_os = "linux")]
        assert!(
            args[0].starts_with("Z:/"),
            "the Windows build runs under wine: {args:?}"
        );
    }

    #[test]
    fn koncepcja_needs_drive_a_for_drive_b() {
        let emu = Emulator::Koncepcja(Default::default());
        let conf = EmulatorConf::builder()
            .transparent(false)
            .break_on_bad_hbl(false)
            .break_on_bad_vbl(false)
            .drive_b("b.dsk".into())
            .build();

        assert!(
            conf.args_for_emu(&emu, &cpclib_common::event::DiscardObserver)
                .is_err()
        );
    }

    #[test]
    fn emulator_from_choice_rejects_only_1984js() {
        assert!(emulator_from_choice(Emu::Emulator1984Js).is_err());
        for choice in [
            Emu::Ace,
            Emu::Winape,
            Emu::Cpcec,
            Emu::Caprice,
            Emu::Amspirit,
            Emu::Amspiritlite,
            Emu::Sugarbox,
            Emu::Cpcemupower,
            Emu::Cpcemu,
            Emu::Cadence,
            Emu::Cpcse,
            Emu::Koncepcja,
            Emu::Drawncpc,
            Emu::Emulator1984,
            Emu::Rvm
        ] {
            assert!(emulator_from_choice(choice).is_ok(), "{choice:?}");
        }
    }

    /// The whole robot bridge, live: launch, screenshot, type, read/write
    /// memory. Ignored by default - it opens a real browser window and
    /// needs the network for the first install.
    #[cfg(feature = "screenshot")]
    #[test]
    #[ignore = "opens a real browser; downloads 1984js on first run"]
    fn the_js1984_robot_bridge_works_end_to_end() {
        let Robot::Js1984(mut robot) = Js1984Robot::launch().expect("launches")
        else {
            unreachable!("Js1984Robot::launch always returns Robot::Js1984")
        };

        // Give the WASM build time to boot before the first native-API call
        // - `retry_native_api_call`'s own 5s window is for a process already
        // listening, not a cold browser+WASM startup.
        std::thread::sleep(Duration::from_secs(5));

        let before = robot.screenshot();
        assert!(before.width() > 0 && before.height() > 0);

        // BASIC's default RAM is zeroed above the interpreter; write a known
        // byte, read it back, exercise both directions against the same
        // address.
        let address = 0x4000u16;
        robot.write_memory(address, &[0x2A]).expect("write");
        let read_back = robot.read_memory(address, 1).expect("read");
        assert_eq!(read_back, vec![0x2A], "the byte just written reads back");

        // The real UI-automation path: click the hidden file input's label,
        // type the absolute path into the native GTK dialog, confirm. Then
        // check not "it didn't error" but that the page's own UI - which
        // app.js updates only on a real, successful load - names this exact
        // file. Not a memory comparison: confirmed live that the loaded
        // program starts running, and altering its own low memory,
        // immediately - there is no wait short enough to catch it
        // unchanged and long enough for the (asynchronous) load to have
        // finished, because those two windows do not overlap.
        let snapshot = Utf8PathBuf::from_path_buf(
            std::fs::canonicalize(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../cpclib-basm/test.sna"
            ))
            .expect("test.sna must exist")
        )
        .unwrap();
        robot.load_snapshot(&snapshot).expect("load_snapshot");
        std::thread::sleep(Duration::from_millis(500));
        let snapshot_name = js1984_robot_api::text(&robot.server, "#snapshotname").unwrap();
        assert_eq!(
            snapshot_name.as_deref(),
            Some("test.sna"),
            "the page's own snapshot-name label must show the file just loaded through the UI"
        );

        robot.type_text("PRINT \"HELLO FROM ROBOT\"\n");
        std::thread::sleep(Duration::from_secs(1));
        let after = robot.screenshot();
        assert_ne!(
            before.as_raw(),
            after.as_raw(),
            "the screen must have changed after typing and pressing return"
        );
    }
}
