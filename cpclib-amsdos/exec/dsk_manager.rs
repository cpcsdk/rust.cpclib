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

use cpclib_amsdos::dskmanager::{DskManagerArgs, DskManagerError, dsk_manager_handle};
use cpclib_common::clap::Parser;

fn main() -> Result<(), DskManagerError> {
    dsk_manager_handle(&DskManagerArgs::parse(), &())
}
