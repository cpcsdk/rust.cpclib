use cpclib_runner::event::EventObserver;
#[allow(unused_imports)]
use cpclib_runner::runner::{Runner, RunnerWithClap};

use crate::task::DEVCART_CMDS;

// The DevCart: the development cartridge, real or emulated by bemu.
crate::define_custom_builder_runner! {
    o: simple: DevCartRunner,
    cpclib_devcart::cli::build_args_parser(),
    DEVCART_CMDS[0],
    "cpclib-devcart",
    env!("CARGO_PKG_VERSION"),
    |matches, o| cpclib_devcart::cli::process(&matches, o)
}
