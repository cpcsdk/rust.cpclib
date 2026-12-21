//! The `devcart` command: talk to a card, real or emulated, from a terminal or a bndbuild task.
//!
//! ```text
//! devcart sna demo.sna                 # the emulated card of bemu (127.0.0.1)
//! devcart --host 192.168.1.40 sna demo.sna
//! devcart rom 6 myrom.rom
//! ```

use std::string::{String, ToString};
use std::vec::Vec;
use std::format;

use cpclib_common::clap::{self, Arg, Command};
use cpclib_common::event::EventObserver;

use crate::net::Client;
use crate::protocol::Request;

/// The environment variable that names the card when `--host` is not given.
pub const HOST_VARIABLE: &str = "DEVCART";

pub fn build_args_parser() -> Command {
    Command::new("devcart")
        .about("Drive a DevCart (the real card, or the one emulated by bemu): send snapshots, ROMs, discs, reset the CPC")
        .version(env!("CARGO_PKG_VERSION"))
        .arg(
            Arg::new("HOST")
                .long("host")
                .short('H')
                .help("The card's address, `host` or `host:port` (default: $DEVCART, else 127.0.0.1, the card emulated by bemu)")
        )
        .subcommand_required(true)
        .subcommand(Command::new("info").about("Describe the card"))
        .subcommand(
            Command::new("sna")
                .about("Restore a snapshot (V1, V2 or V3, compressed or not) on the CPC and run it")
                .arg(Arg::new("FILE").required(true))
        )
        .subcommand(Command::new("reset").about("Reset the CPC"))
        .subcommand(
            Command::new("rom")
                .about("Put a ROM (16 KB at most) in a slot (0-31)")
                .arg(
                    Arg::new("SLOT")
                        .required(true)
                        .value_parser(clap::value_parser!(u8).range(0..32))
                )
                .arg(Arg::new("FILE").required(true))
        )
        .subcommand(
            Command::new("rom-off").about("Empty a ROM slot").arg(
                Arg::new("SLOT")
                    .required(true)
                    .value_parser(clap::value_parser!(u8).range(0..32))
            )
        )
        .subcommand(
            Command::new("disc")
                .about("Put a disc image (DSK, extended DSK or HFE) in the card's drive, drive B of the CPC")
                .arg(Arg::new("FILE").required(true))
        )
        .subcommand(Command::new("eject").about("Take the disc out of the card's drive"))
        .subcommand(
            Command::new("console").about("Print what the CPC wrote on the card's console port (&FBDF)")
        )
}

fn read(path: &str) -> Result<Vec<u8>, String> {
    // fs_err's errors name the file
    fs_err::read(path).map_err(|e| e.to_string())
}

pub fn process(matches: &clap::ArgMatches, o: &dyn EventObserver) -> Result<(), String> {
    let host = matches
        .get_one::<String>("HOST")
        .cloned()
        .or_else(|| std::env::var(HOST_VARIABLE).ok())
        .unwrap_or_else(|| "127.0.0.1".to_string());

    let (name, sub) = matches.subcommand().expect("a subcommand is required");
    let request = match name {
        "info" => Request::Hello,
        "sna" => Request::PutSna(read(sub.get_one::<String>("FILE").unwrap())?),
        "reset" => Request::Reset,
        "rom" => {
            Request::RomLoad {
                slot: *sub.get_one::<u8>("SLOT").unwrap(),
                data: read(sub.get_one::<String>("FILE").unwrap())?
            }
        },
        "rom-off" => {
            Request::RomOff {
                slot: *sub.get_one::<u8>("SLOT").unwrap()
            }
        },
        "console" => Request::Console,
        "disc" => Request::DiscInsert(read(sub.get_one::<String>("FILE").unwrap())?),
        "eject" => Request::DiscEject,
        other => unreachable!("{other}")
    };

    let mut client = Client::connect(&host).map_err(|e| format!("the DevCart at {host}: {e}"))?;
    let answer = client.call(&request)?;
    let text = String::from_utf8_lossy(&answer);
    if !text.is_empty() {
        o.emit_stdout(&text);
    }
    Ok(())
}
