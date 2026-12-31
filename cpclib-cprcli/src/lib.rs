//! `cprcli`: shows what is in CPR files, the cartridges of the CPC+, and compares them.

use std::collections::HashSet;

use cpclib_common::camino::Utf8PathBuf;
use cpclib_common::clap::{self, CommandFactory, Parser};
use cpclib_common::event::EventObserver;
use cpclib_common::{clap_parse_number, existing_utf8pathbuf_value_parser};
use cpclib_cpr::Cpr;

pub mod commands;

use commands::Command;

/// Command line CPR analysis
#[derive(Parser, Debug)]
#[command(name = "cpclib-cprcli", version)]
pub struct CprCliArgs {
    /// Show information about the CPR
    #[arg(long)]
    pub info: bool,

    /// Select banks of interest
    #[arg(long = "bank", value_name = "SELECTED_BANKS", value_delimiter = ',', value_parser = parse_bank)]
    pub banks: Vec<u8>,

    /// Get the memory of interest
    #[arg(long)]
    pub dump: bool,

    /// The CPR file to read.
    #[arg(long, value_name = "INPUT", value_parser = existing_utf8pathbuf_value_parser)]
    pub cpr1: Utf8PathBuf,

    /// The CPR file to compare with.
    #[arg(long, value_name = "INPUT2", value_parser = existing_utf8pathbuf_value_parser)]
    pub cpr2: Option<Utf8PathBuf>
}

fn parse_bank(arg: &str) -> Result<u8, String> {
    match clap_parse_number(arg)? {
        bank @ 0..32 => Ok(bank),
        bank => Err(format!("{bank} is not in 0..32"))
    }
}

/// Build the clap Command for cprcli
pub fn build_command() -> clap::Command {
    CprCliArgs::command()
}

/// Does what the command line asks.
pub fn run(args: &CprCliArgs, o: &dyn EventObserver) -> Result<(), String> {
    let command = if args.info {
        Command::Info
    }
    else if args.dump {
        Command::Dump
    }
    else {
        return Err("No command provided".to_string());
    };

    let load = |fname: &Utf8PathBuf| {
        Cpr::load(fname).map_err(|e| format!("Failed to load {fname}: {e:?}"))
    };
    let mut cpr = load(&args.cpr1)?;
    let mut cpr2 = args.cpr2.as_ref().map(load).transpose()?;

    if !args.banks.is_empty() {
        keep_banks(&args.banks, &mut cpr, cpr2.as_mut(), o);
    }

    command.handle(&mut cpr, cpr2.as_mut(), o);
    Ok(())
}

/// Removes the banks that are not in `banks`.
fn keep_banks(banks: &[u8], cpr: &mut Cpr, cpr2: Option<&mut Cpr>, o: &dyn EventObserver) {
    let mut cprs = [Some(cpr), cpr2].into_iter().flatten().collect::<Vec<_>>();
    let available = cprs
        .iter()
        .flat_map(|cpr| cpr.banks().iter().map(|b| b.number()))
        .collect::<HashSet<u8>>();
    let to_keep = banks.iter().copied().collect::<HashSet<u8>>();

    let missing = &to_keep - &available;
    if !missing.is_empty() {
        o.emit_stderr(&format!("These banks are not available {missing:?}\n"));
    }

    // (a bank may be in one of the cartridges only)
    for bank in &available - &to_keep {
        for cpr in &mut cprs {
            cpr.remove_bank(bank as _);
        }
    }
}

#[cfg(test)]
mod tests {
    use cpclib_common::event::CapturingObserver;

    use super::*;

    const CPR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/IK.cpr");

    fn said(options: &[&str]) -> Result<(String, String), String> {
        let line = [&["cprcli", "--cpr1", CPR], options].concat();
        let args = CprCliArgs::try_parse_from(line).map_err(|e| e.to_string())?;
        let o = CapturingObserver::new();
        run(&args, &o)?;
        Ok((o.stdout_joined(), format!("{:?}", o.get_stderr())))
    }

    #[test]
    fn only_the_banks_asked_are_shown() {
        let (all, _) = said(&["--dump"]).unwrap();
        assert!(all.contains("Bank cb00") && all.contains("Bank cb02"));
        let (some, _) = said(&["--dump", "--bank", "0,0x1"]).unwrap();
        assert!(some.contains("Bank cb00") && some.contains("Bank cb01"));
        assert!(!some.contains("Bank cb02"));
    }

    #[test]
    fn a_command_is_wanted_and_a_bank_that_exists() {
        assert!(said(&[]).is_err());
        assert!(said(&["--info", "--bank", "32"]).is_err());
        assert!(said(&["--info", "--cpr2", CPR]).unwrap().0.contains("OK"));
    }
}
