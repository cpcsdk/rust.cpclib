//! The DevCart: a development cartridge for the Amstrad CPC 6128.
//!
//! The card plugs on the expansion port. A PC sends it a snapshot over the network; the card
//! resets the CPC, takes the place of its lower ROM with a small restore stub, and the stub copies
//! the snapshot's memory and hardware state from the card before it jumps to the snapshot's PC.
//!
//! This crate holds what is shared by every incarnation of the card:
//! - [`sna`]: the snapshots it accepts (V1, V2, V3 with RLE-compressed memory chunks), parsed
//!   without `std`;
//! - [`card`]: the card's behaviour as seen from the CPC's bus (what the CPLD does), the
//!   reference for the emulated card (bemu) and for the hardware;
//! - [`protocol`]: the frames exchanged with the PC;
//! - `net` (feature `std`): a TCP client for the PC and a server for the emulated card;
//! - `cli` (feature `cli`): the `devcart` command, used by bndbuild.
//!
//! The core is `no_std` (with `alloc`), so the card's firmware can use it too.

#![no_std]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

pub mod card;
pub mod crc;
pub mod protocol;
pub mod sna;
pub mod stub;

#[cfg(feature = "std")]
pub mod net;

#[cfg(feature = "cli")]
pub mod cli;

/// The TCP port the card listens to by default.
pub const DEFAULT_PORT: u16 = 6128;
/// The TCP port of the card's CPC Booster+ serial port (its UART, &FF00-&FF27 on the CPC side): the
/// bytes the CPC sends there come out of this socket, the bytes written to it reach the CPC.
pub const BOOSTER_PORT: u16 = 6129;
