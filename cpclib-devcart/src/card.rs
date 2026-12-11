//! The card as the CPC sees it: what the CPLD does on the bus, and what the card does with the
//! PC's requests. An emulator drives it from its expansion port (one call per bus event), the
//! firmware from the CPLD's reports.
//!
//! The card's memory, as the CPC reads it:
//! - while it restores a snapshot (from the reset it asked to the snapshot's first instruction),
//!   the restore stub over &0000-&3FFF and, while the stub turns it on, the data window over
//!   &C000-&FFFF;
//! - the upper ROMs loaded in its slots (0-31), over &C000-&FFFF when the CPC selects them.
//!
//! The card also holds the disc of the drive it emulates on the CPC's external drive port (drive
//! B): the firmware turns it into the drive's signals, an emulator puts it in its drive B
//! ([`Card::take_disc_change`]).
//!
//! The card answers a read in place of the CPC's ROM (ROMDIS) or RAM (RAMDIS), whichever the Gate
//! Array selected: [`Card::read`] says which.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::vec::Vec;

use crate::protocol::{PROTOCOL_VERSION, Request, Response};
use crate::sna::Snapshot;
use crate::stub::{self, PAGE_SIZE, PORT_CONSOLE, PORT_CTRL, PORT_ID, PORT_PAGE};

pub const ROM_SLOTS: usize = 32;
/// The console's buffer: the oldest bytes go when it is full.
const CONSOLE_SIZE: usize = 64 * 1024;

/// Which of the CPC's chips the card takes the place of for a read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disable {
    /// ROMDIS: the CPC's ROM was selected.
    Rom,
    /// RAMDIS: the CPC's RAM was.
    Ram
}

#[derive(Default)]
pub struct Card {
    /// The restore stub's page, its tables filled for the snapshot (empty: none).
    stub: Vec<u8>,
    /// The data window's pages.
    pages: Vec<Vec<u8>>,
    /// The stub is served over &0000-&3FFF.
    overlay: bool,
    /// The data window is served over &C000-&FFFF.
    window: bool,
    window_page: u8,
    /// The opcode at the stub's exit was fetched: the next fetch is the snapshot's.
    leaving: bool,
    /// A reset boots the stub (until the stub leaves: a machine may reset several times while
    /// /RESET is low).
    restore_on_reset: bool,
    /// The card wants the CPC reset.
    reset_request: bool,
    roms: [Option<Box<[u8]>>; ROM_SLOTS],
    /// The upper ROM the CPC selected (&DFxx).
    rom_selected: u8,
    /// The CRTC's registers as the CPC wrote them (the CRTC cannot be read back).
    crtc: [u8; 18],
    crtc_selected: u8,
    console: VecDeque<u8>,
    /// The disc in the card's drive.
    disc: Option<Vec<u8>>,
    /// The disc was put in or taken out since [`Card::take_disc_change`].
    disc_changed: bool
}

/// What a disc image is, from its first bytes: `None` when the card does not know it.
pub fn disc_format(image: &[u8]) -> Option<&'static str> {
    let head = image.get(..8)?;
    if head.eq_ignore_ascii_case(b"MV - CPC") {
        Some("DSK")
    }
    else if head.eq_ignore_ascii_case(b"EXTENDED") {
        Some("extended DSK")
    }
    else if head == b"HXCPICFE" || head == b"HXCHFEV3" {
        Some("HFE")
    }
    else {
        None
    }
}

impl Card {
    pub fn new() -> Self {
        Self::default()
    }

    // ---- the bus ----

    /// An opcode fetch begins at `address` (/M1 and /MREQ fall), before its byte is read.
    pub fn opcode_fetch(&mut self, address: u16) {
        if self.leaving {
            // the snapshot's first instruction: the stub and the window go
            self.leaving = false;
            self.overlay = false;
            self.window = false;
            self.restore_on_reset = false;
        }
        else if self.overlay && address == stub::EXIT_JP {
            self.leaving = true;
        }
    }

    /// The byte the card answers for a memory read at `address` (`rom`: the Gate Array selected a
    /// ROM there, /ROMEN low), and which chip of the CPC it takes the place of.
    pub fn read(&self, address: u16, rom: bool) -> Option<(u8, Disable)> {
        let disable = if rom { Disable::Rom } else { Disable::Ram };
        let offset = usize::from(address & 0x3FFF);
        if self.overlay && address < 0x4000 {
            return self.stub.get(offset).map(|&byte| (byte, disable));
        }
        if address >= 0xC000 {
            if self.window {
                let byte = self
                    .pages
                    .get(usize::from(self.window_page))
                    .map_or(0xFF, |page| page[offset]);
                return Some((byte, disable));
            }
            if rom {
                if let Some(Some(data)) = self.roms.get(usize::from(self.rom_selected)) {
                    return Some((data[offset], Disable::Rom));
                }
            }
        }
        None
    }

    /// An OUT: to the card's ports, or one the card watches.
    pub fn io_write(&mut self, port: u16, value: u8) {
        match port {
            PORT_PAGE => self.window_page = value,
            PORT_CTRL => self.window = value & 1 != 0,
            PORT_CONSOLE => {
                if self.console.len() == CONSOLE_SIZE {
                    self.console.pop_front();
                }
                self.console.push_back(value);
            },
            _ => {}
        }
        // the upper ROM selection (A13 low)
        if port & 0x2000 == 0 {
            self.rom_selected = value;
        }
        // the CRTC (A14 low): A9-A8 00 select, 01 write
        if port & 0x4000 == 0 {
            match (port >> 8) & 3 {
                0 => self.crtc_selected = value & 0x1F,
                1 => {
                    if let Some(register) = self.crtc.get_mut(usize::from(self.crtc_selected)) {
                        *register = value;
                    }
                },
                _ => {}
            }
        }
    }

    /// An IN: the byte the card puts on the bus, if the port is its.
    pub fn io_read(&self, port: u16) -> Option<u8> {
        (port == PORT_ID).then_some(b'D')
    }

    /// The card wants the CPC reset (once: the request is taken).
    pub fn take_reset_request(&mut self) -> bool {
        core::mem::take(&mut self.reset_request)
    }

    /// The CPC was reset (/RESET rose).
    pub fn cpc_reset(&mut self) {
        self.overlay = self.restore_on_reset && !self.stub.is_empty();
        self.window = false;
        self.window_page = 0;
        self.leaving = false;
        self.rom_selected = 0;
    }

    // ---- what the card knows ----

    /// The card is restoring a snapshot (the stub is served).
    pub fn restoring(&self) -> bool {
        self.overlay
    }

    pub fn crtc_registers(&self) -> &[u8; 18] {
        &self.crtc
    }

    pub fn rom(&self, slot: usize) -> Option<&[u8]> {
        self.roms.get(slot).and_then(|rom| rom.as_deref())
    }

    // ---- the PC's requests ----

    /// Restore `sna` at the next reset, and ask for it.
    pub fn put_sna(&mut self, bytes: &[u8]) -> Result<Snapshot, Response> {
        let sna = Snapshot::parse(bytes).map_err(|e| Response::error(format!("snapshot: {e}")))?;
        let restore = stub::restore(&sna).map_err(Response::error)?;
        self.stub = restore.stub;
        self.pages = restore.pages;
        self.restore_on_reset = true;
        self.reset_request = true;
        Ok(sna)
    }

    pub fn handle(&mut self, request: Request) -> Response {
        match request {
            Request::Hello => {
                Response::ok_text(format!(
                    "DevCart protocol {PROTOCOL_VERSION}, {} ROM slots used, drive B {}",
                    self.roms.iter().filter(|rom| rom.is_some()).count(),
                    if self.disc.is_some() { "full" } else { "empty" }
                ))
            },
            Request::PutSna(bytes) => {
                match self.put_sna(&bytes) {
                    Ok(sna) => {
                        Response::ok_text(format!(
                            "snapshot V{} restored: {} KB of RAM, PC &{:04X}",
                            sna.version(),
                            sna.block_count() * 16,
                            sna.pc()
                        ))
                    },
                    Err(error) => error
                }
            },
            Request::Reset => {
                self.restore_on_reset = false;
                self.reset_request = true;
                Response::ok_text("CPC reset")
            },
            Request::RomLoad { slot, data } => {
                if usize::from(slot) >= ROM_SLOTS {
                    return Response::error(format!("no ROM slot {slot} (0-31)"));
                }
                if data.len() > PAGE_SIZE {
                    return Response::error(format!(
                        "a ROM of {} bytes (16384 at most)",
                        data.len()
                    ));
                }
                let mut rom = alloc::vec![0xff; PAGE_SIZE];
                rom[..data.len()].copy_from_slice(&data);
                self.roms[usize::from(slot)] = Some(rom.into_boxed_slice());
                Response::ok_text(format!("ROM {slot} loaded"))
            },
            Request::RomOff { slot } => {
                match self.roms.get_mut(usize::from(slot)) {
                    Some(rom) => {
                        *rom = None;
                        Response::ok_text(format!("ROM {slot} off"))
                    },
                    None => Response::error(format!("no ROM slot {slot} (0-31)"))
                }
            },
            Request::Console => Response::Ok(Vec::from(core::mem::take(&mut self.console))),
            Request::DiscInsert(image) => {
                let Some(format) = disc_format(&image)
                else {
                    return Response::error("not a disc image (DSK, extended DSK or HFE)");
                };
                let text = format!("{format} of {} KB in drive B", image.len() / 1024);
                self.disc = Some(image);
                self.disc_changed = true;
                Response::ok_text(text)
            },
            Request::DiscEject => {
                if self.disc.take().is_some() {
                    self.disc_changed = true;
                    Response::ok_text("drive B empty")
                }
                else {
                    Response::ok_text("drive B was empty")
                }
            },
        }
    }

    // ---- the drive ----

    /// The disc in the card's drive.
    pub fn disc(&self) -> Option<&[u8]> {
        self.disc.as_deref()
    }

    /// The disc the PC put in the drive since the last call (`Some(None)`: the drive was
    /// emptied), for an emulator to put in its drive B.
    pub fn take_disc_change(&mut self) -> Option<Option<Vec<u8>>> {
        if core::mem::take(&mut self.disc_changed) {
            Some(self.disc.clone())
        }
        else {
            None
        }
    }
}

#[cfg(test)]
mod test {
    use alloc::vec;

    use super::*;
    use crate::sna::offset;

    #[test]
    fn a_snapshot_boots_the_stub_until_its_exit() {
        let mut card = Card::new();
        let sna = Snapshot::build_v2(
            &[(offset::PC, 0x00), (offset::PC + 1, 0x80)],
            &vec![0x55; 0x10000]
        );
        assert!(matches!(card.handle(Request::PutSna(sna)), Response::Ok(_)));
        assert!(card.take_reset_request());
        assert!(!card.take_reset_request(), "asked once");
        assert_eq!(card.read(0x0000, true), None, "not before the reset");

        card.cpc_reset();
        card.cpc_reset();
        assert_eq!(
            card.read(0x0000, true),
            Some((0xF3, Disable::Rom)),
            "DI, after any resets"
        );
        assert_eq!(card.read(0x0001, false).map(|r| r.1), Some(Disable::Ram));

        // the window
        assert_eq!(card.read(0xC000, false), None);
        card.io_write(PORT_PAGE, 2);
        card.io_write(PORT_CTRL, 1);
        assert_eq!(card.read(0xC000, false), Some((0x55, Disable::Ram)));

        // the exit, then the snapshot's first fetch
        card.opcode_fetch(stub::EXIT_JP);
        assert!(card.restoring());
        card.opcode_fetch(0x8000);
        assert!(!card.restoring());
        assert_eq!(card.read(0x0000, true), None);
        assert_eq!(card.read(0xC000, false), None);

        // a plain reset does not restore again
        card.handle(Request::Reset);
        card.cpc_reset();
        assert!(!card.restoring());
    }

    #[test]
    fn roms_answer_when_selected() {
        let mut card = Card::new();
        card.handle(Request::RomLoad {
            slot: 6,
            data: vec![1, 2, 3]
        });
        assert_eq!(card.read(0xC000, true), None);
        card.io_write(0xDF00, 6);
        assert_eq!(card.read(0xC001, true), Some((2, Disable::Rom)));
        assert_eq!(card.read(0xC003, true), Some((0xFF, Disable::Rom)));
        assert_eq!(card.read(0xC001, false), None, "the RAM's");
        card.handle(Request::RomOff { slot: 6 });
        assert_eq!(card.read(0xC001, true), None);
        assert!(matches!(
            card.handle(Request::RomLoad {
                slot: 32,
                data: vec![]
            }),
            Response::Error(_)
        ));
    }

    #[test]
    fn the_crtc_and_the_console_are_watched() {
        let mut card = Card::new();
        card.io_write(0xBC00, 12);
        card.io_write(0xBD00, 0x30);
        assert_eq!(card.crtc_registers()[12], 0x30);
        card.io_write(PORT_CONSOLE, b'O');
        card.io_write(PORT_CONSOLE, b'K');
        assert_eq!(card.handle(Request::Console), Response::Ok(b"OK".to_vec()));
        assert_eq!(card.handle(Request::Console), Response::Ok(vec![]));
        assert_eq!(card.io_read(PORT_ID), Some(b'D'));
    }

    #[test]
    fn discs_go_in_drive_b() {
        let mut card = Card::new();
        assert_eq!(card.take_disc_change(), None);
        assert!(matches!(
            card.handle(Request::DiscInsert(vec![0; 256])),
            Response::Error(_)
        ));
        assert_eq!(card.take_disc_change(), None, "refused");

        let mut dsk = b"EXTENDED CPC DSK File\r\nDisk-Info\r\n".to_vec();
        dsk.resize(256, 0);
        assert!(matches!(
            card.handle(Request::DiscInsert(dsk.clone())),
            Response::Ok(_)
        ));
        assert_eq!(card.disc(), Some(&dsk[..]));
        assert_eq!(card.take_disc_change(), Some(Some(dsk)));
        assert_eq!(card.take_disc_change(), None, "once");

        card.handle(Request::DiscEject);
        assert_eq!(card.take_disc_change(), Some(None));
        card.handle(Request::DiscEject);
        assert_eq!(card.take_disc_change(), None, "already empty");
    }
}
