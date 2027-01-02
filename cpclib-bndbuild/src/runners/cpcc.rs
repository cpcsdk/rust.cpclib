use std::marker::PhantomData;

use clap::{Arg, ArgAction, Command, CommandFactory, FromArgMatches};
use cpclib_runner::event::EventObserver;
use cpclib_runner::runner::exec::RunnerWithClapMatches;
use cpclib_runner::runner::{Runner, RunnerWithClap};

use crate::task::CPCC_CMDS;

pub struct CpccRunner<E: EventObserver> {
    command: Command,
    _phantom: PhantomData<E>
}

impl<E: EventObserver> Default for CpccRunner<E> {
    fn default() -> Self {
        let command = <cpclib_cc::cli::Args as CommandFactory>::command()
            .name(CPCC_CMDS[0])
            .no_binary_name(true)
            .disable_help_flag(true)
            .disable_version_flag(true)
            .arg(
                Arg::new("help")
                    .long("help")
                    .short('h')
                    .action(ArgAction::SetTrue)
                    .exclusive(true)
            )
            .arg(
                Arg::new("version")
                    .long("version")
                    .short('V')
                    .help("Print version")
                    .action(ArgAction::SetTrue)
                    .exclusive(true)
            );
        Self {
            command,
            _phantom: PhantomData
        }
    }
}

impl<E: EventObserver + 'static> RunnerWithClap for CpccRunner<E> {
    fn get_clap_command(&self) -> &Command {
        &self.command
    }
}

impl<E: EventObserver + 'static> RunnerWithClapMatches for CpccRunner<E> {}

impl<E: EventObserver + 'static> Runner for CpccRunner<E> {
    type EventObserver = E;

    fn inner_run<S: AsRef<str>>(&self, itr: &[S], o: &E) -> Result<(), String> {
        let itr: Vec<&str> = itr.iter().map(|s| s.as_ref()).collect();
        let matches = self.get_matches(&itr, o)?;
        if matches.is_none() {
            return Ok(());
        }
        let matches = matches.unwrap();

        if matches.get_flag("version") {
            o.emit_stdout(&format!("cpcc {}\n", env!("CARGO_PKG_VERSION")));
            return Ok(());
        }

        let args = cpclib_cc::cli::Args::from_arg_matches(&matches).map_err(|e| e.to_string())?;
        // an error shows the lines of C it is about
        let said = cpclib_cc::cli::execute(args, false).map_err(|e| e.to_string())?;
        o.emit_stdout(&said.output);
        for warning in &said.warnings {
            o.emit_stderr(warning);
        }
        Ok(())
    }

    fn get_command(&self) -> &str {
        CPCC_CMDS[0]
    }
}
