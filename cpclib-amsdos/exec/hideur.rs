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
use cpclib_amsdos::hideur::{HideurArgs, HideurError, hideur_handle};
use cpclib_common::clap::Parser;

fn main() -> Result<(), HideurError> {
    hideur_handle(&HideurArgs::parse(), &())
}
