//! The debug information emulators read beside a program: its breakpoints and
//! its symbols, as RIFF chunks (carried by a snapshot or a cartridge) or as
//! files.
//!
//! - [`RemuChunk`] (`REMU`): breakpoints - plain, and ACE's advanced ones
//!   ([`AdvancedRemuBreakPoint`]) - labels and aliases, as rasm and basm write
//!   them for ACE;
//! - [`AceBreakPointChunk`] (`BRKC`) and [`AceSymbolChunk`] (`SYMB`): ACE's own;
//! - [`WinapeBreakPointChunk`] (`BRKS`): WinAPE's breakpoints;
//! - [`WabpChunk`]: WinAPE's breakpoints as its WABP file holds them.
//!
//! Neither snapshots nor cartridges are needed to make them: `cpclib-sna` and
//! `cpclib-cpr` both carry them, and re-export them.

mod ace;
mod remu;
mod wabp;
mod winape;

pub use ace::*;
pub use remu::*;
pub use wabp::*;
pub use winape::*;
