use cpclib_cprcli::CprCliArgs;
use cpclib_runner::event::EventObserver;
#[allow(unused_imports)]
use cpclib_runner::runner::Runner;
use cpclib_runner::runner::exec::RunnerWithClapDerive;

use crate::task::CPR_CMDS;

// Using the macro to generate all the boilerplate
crate::define_clap_derive_runner! {
    o:
    CprCliRunner,
    CprCliArgs,
    CPR_CMDS[0],
    concat!("cpr ", env!("CARGO_PKG_VERSION")),
    |cli, o| cpclib_cprcli::run(&cli, o)
}
