use clap::Parser;
use cpclib_cc::cli::{Args, run};

fn main() {
    if let Err(e) = run(Args::parse()) {
        eprintln!("{}", e.to_string().trim_end());
        std::process::exit(1);
    }
}
