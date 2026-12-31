use std::process::ExitCode;

use cpclib_common::event::EventObserver;

#[derive(Debug)]
struct Console;

impl EventObserver for Console {
    fn emit_stdout(&self, s: &str) {
        print!("{s}")
    }

    fn emit_stderr(&self, s: &str) {
        eprint!("{s}")
    }
}

fn main() -> ExitCode {
    match cpclib_crocli::run(&cpclib_crocli::build_command().get_matches(), &Console) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
