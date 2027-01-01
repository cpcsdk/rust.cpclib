use std::process::ExitCode;

use cpclib_common::clap::Parser;
use cpclib_cprcli::CprCliArgs;

fn main() -> ExitCode {
    match cpclib_cprcli::run(&CprCliArgs::parse(), &()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
