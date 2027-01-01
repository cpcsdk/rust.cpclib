#![deny(
    missing_debug_implementations,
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
use cpclib_common::event::DiscardObserver;
use cpclib_imgconverter::{Img2CpcArgs, built_info, process_img2cpc};

fn main() -> anyhow::Result<()> {
    let desc_before = format!(
        "Profile {} compiled: {}",
        built_info::PROFILE,
        built_info::BUILT_TIME_UTC
    );

    let matches = Img2CpcArgs::command()
        .before_help(desc_before)
        .get_matches();
    process_img2cpc(&Img2CpcArgs::from_arg_matches(&matches)?, &DiscardObserver)
}
