#![deny(
    missing_copy_implementations,
    trivial_casts,
    trivial_numeric_casts,
    unused_import_braces,
    unused_qualifications,
    nonstandard_style,
    rust_2018_idioms,
    unused,
    warnings
)]
#![deny(clippy::pedantic)]

use cpclib_common::clap::{CommandFactory, FromArgMatches};
use cpclib_xfertool::{XferArgs, built_info, process};

fn main() -> anyhow::Result<()> {
    let desc_before = format!(
        "Profile {} compiled: {}",
        built_info::PROFILE,
        built_info::BUILT_TIME_UTC
    );

    let matches = XferArgs::command().before_help(desc_before).get_matches();
    process(&XferArgs::from_arg_matches(&matches)?, &())
}
