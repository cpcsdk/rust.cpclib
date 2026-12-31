use std::process::ExitCode;

use clap::Parser;
use cpclib_crocli::CroCliArgs;

fn main() -> ExitCode {
    match cpclib_crocli::run(&CroCliArgs::parse(), &()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
