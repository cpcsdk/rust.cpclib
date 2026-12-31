use std::marker::PhantomData;

use cpclib_runner::event::EventObserver;
use cpclib_runner::runner::exec::RunnerWithClapMatches;
use cpclib_runner::runner::{Runner, RunnerWithClap};

use crate::built_info;
use crate::task::CRO_CMDS;

pub const CROCLI_CMD: &str = "CROCLI";

pub struct CroCliRunner<E: EventObserver> {
    command: clap::Command,
    _phantom: PhantomData<E>
}

impl<E: EventObserver> Default for CroCliRunner<E> {
    fn default() -> Self {
        let command = cpclib_crocli::build_command();
        let command = command
            .name("cro")
            .no_binary_name(true)
            .disable_help_flag(true)
            .disable_version_flag(true)
            .arg(
                clap::Arg::new("help")
                    .long("help")
                    .short('h')
                    .action(clap::ArgAction::SetTrue)
                    .exclusive(true)
            )
            .arg(
                clap::Arg::new("version")
                    .long("version")
                    .short('V')
                    .help("Print version")
                    .action(clap::ArgAction::SetTrue)
                    .exclusive(true)
            )
            .after_help(format!(
                "cro {} embedded by {} {}",
                env!("CARGO_PKG_VERSION"),
                built_info::PKG_NAME,
                built_info::PKG_VERSION
            ));
        Self {
            command,
            _phantom: Default::default()
        }
    }
}

impl<E: EventObserver> RunnerWithClap for CroCliRunner<E> {
    fn get_clap_command(&self) -> &clap::Command {
        &self.command
    }
}

impl<E: EventObserver> RunnerWithClapMatches for CroCliRunner<E> {}

impl<E: EventObserver> Runner for CroCliRunner<E> {
    type EventObserver = E;

    fn inner_run<S: AsRef<str>>(&self, itr: &[S], o: &E) -> Result<(), String> {
        let matches = self.get_matches(itr, o)?;

        if matches.is_none() {
            return Ok(());
        }
        let args = matches.unwrap();

        cpclib_crocli::run(&args, o)
    }

    fn get_command(&self) -> &str {
        CRO_CMDS[0]
    }
}
