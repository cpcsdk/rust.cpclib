use cpclib_runner::event::EventObserver;
#[allow(unused_imports)]
use cpclib_runner::runner::Runner;
use cpclib_runner::runner::exec::RunnerWithClapDerive;
use cpclib_xfertool::{XferArgs, built_info, process};

use crate::task::XFER_CMDS;

// Using the macro to generate all the boilerplate
crate::define_clap_derive_runner! {
    o:
    XferRunner,
    XferArgs,
    XFER_CMDS[0],
    format!("{} {}", built_info::PKG_NAME, built_info::PKG_VERSION),
    |cli, o| process(&cli, o).map_err(|e| e.to_string())
}
