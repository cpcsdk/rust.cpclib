use std::fmt::Debug;
use std::marker::PhantomData;
use std::sync::Arc;

use clap::{Arg, ArgAction, Command, CommandFactory, Parser};
use cpclib_asm::EnvEventObserver;
use cpclib_asm::orgams::convert_from_to;
use cpclib_basm::BasmArgs;
use cpclib_common::camino::Utf8PathBuf;
use cpclib_common::itertools::Itertools;
use cpclib_runner::emucontrol::{EmuCli, handle_arguments};
use cpclib_runner::event::EventObserver;
use cpclib_runner::runner::assembler::ExternAssembler;
use cpclib_runner::runner::exec::{RunnerWithClapDerive, RunnerWithClapMatches};

use super::{Runner, RunnerWithClap};
use crate::built_info;
use crate::task::{ASM_CMDS, BASM_CMDS, ORGAMS_CMDS};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Assembler {
    /// `asm`: the same command line for every assembler (see `runners::asm`)
    Facade,
    Basm,
    Orgams,
    Extern(ExternAssembler)
}

impl Assembler {
    pub fn get_command(&self) -> &str {
        match self {
            Assembler::Facade => ASM_CMDS[0],
            Assembler::Basm => BASM_CMDS[0],
            Assembler::Orgams => ORGAMS_CMDS[0],
            Assembler::Extern(a) => a.get_command()
        }
    }

    /// Returns all embedded assembler variants (excludes Extern)
    pub fn all_embedded() -> impl Iterator<Item = Self> {
        [Self::Basm, Self::Orgams].into_iter()
    }

    /// Returns all assembler variants including external ones
    pub fn all() -> impl Iterator<Item = Self> {
        Self::all_embedded()
            .chain(std::iter::once(Self::Facade))
            .chain(ExternAssembler::all().map(Self::Extern))
    }
}

#[derive(Parser, Debug)]
struct Orgams {
    #[arg(
        short,
        long,
        value_name = "DATA_SOURCE",
        help = "Data source (a folder for using albireo or a disc image)",
        default_value = "."
    )]
    from: Utf8PathBuf,

    #[arg(
        short,
        long,
        help = "Completely hide the emulator window",
        default_value = "false"
    )]
    transparent: bool,

    // all other arguments are imported from the orgams command
    #[command(flatten)]
    orgams: cpclib_runner::emucontrol::OrgamsCli
}

pub struct OrgamsRunner<E: EventObserver> {
    command: clap::Command,
    _phantom: PhantomData<E>
}

impl<E: EventObserver> Default for OrgamsRunner<E> {
    fn default() -> Self {
        let command = <Orgams as CommandFactory>::command()
            .name("orgams")
            .no_binary_name(true)
            .disable_help_flag(true)
            .disable_version_flag(true)
            .arg(
                Arg::new("help")
                    .long("help")
                    .short('h')
                    .action(ArgAction::SetTrue)
                    .exclusive(true) // does not seem to work
            )
            .arg(
                Arg::new("version")
                    .long("version")
                    .short('V')
                    .help("Print version")
                    .action(ArgAction::SetTrue)
                    .exclusive(true) // does not seem to work
            );
        Self {
            command,
            _phantom: Default::default()
        }
    }
}

impl<E: EventObserver + Clone + 'static> RunnerWithClap for OrgamsRunner<E> {
    fn get_clap_command(&self) -> &Command {
        &self.command
    }
}

impl<E: EventObserver + Clone + 'static> RunnerWithClapMatches for OrgamsRunner<E> {}

impl<E: EventObserver + Clone + 'static> Runner for OrgamsRunner<E> {
    type EventObserver = E;

    fn inner_run<S: AsRef<str>>(&self, itr: &[S], o: &E) -> Result<(), String> {
        let matches = {
            let itr = itr.iter().map(|s| s.as_ref()).collect_vec();

            self.get_matches(&itr, o)?
        };
        if matches.is_none() {
            return Ok(());
        }
        let matches = matches.unwrap();

        let from = matches.get_one::<Utf8PathBuf>("from").unwrap();

        let transparent = matches.get_flag("transparent");

        if matches.get_flag("basm2orgamsa") {
            if from.is_dir() {
                let src = matches.get_one::<String>("src").unwrap();
                let tgt = matches.get_one::<String>("dst").unwrap();
                convert_from_to(from.join(src), from.join(tgt)).map_err(|e| e.to_string())
            }
            else {
                unimplemented!()
            }
        }
        else {
            let mut real_arguments = Vec::new();
            real_arguments.push("orgams");

            if from.is_dir() {
                real_arguments.push("--albireo");
            }
            else {
                real_arguments.push("--drivea");
            }
            real_arguments.push(from.as_str());

            real_arguments.push("--emulator");
            real_arguments.push("ace");

            if transparent {
                real_arguments.push("--transparent");
            }

            real_arguments.push("orgams");

            real_arguments.push("--src");
            real_arguments.push(matches.get_one::<String>("src").unwrap());

            if let Some(dst) = matches.get_one::<String>("dst") {
                real_arguments.push("--dst");
                real_arguments.push(dst);
            }

            if matches.get_flag("orgamsa2orgamsb") {
                real_arguments.push("--orgamsa2orgamsb");
            }
            if matches.get_flag("orgamsb2orgamsa") {
                real_arguments.push("--orgamsb2orgamsa");
            }

            let mut need_k = false;
            // XXX find a way to not duplicate everything and automatise it because this is fucking stupid...
            //     Maybe clap provides already everythong
            if matches.get_flag("edit") {
                real_arguments.push("--edit");
                need_k = true;
            }
            if matches.get_flag("jump") {
                real_arguments.push("--jump");
                need_k = true;
            }

            if need_k {
                real_arguments.insert(1, "-k");
            }

            let cli = EmuCli::parse_from(real_arguments);
            handle_arguments(cli, o)
        }
    }

    fn get_command(&self) -> &str {
        "orgams"
    }
}

pub struct BasmRunner<E: EventObserver> {
    command: clap::Command,
    _phantom: PhantomData<E>
}

impl<E: EventObserver> Default for BasmRunner<E> {
    fn default() -> Self {
        let command = cpclib_basm::build_args_parser();
        // let mut command = command.group(
        // ArgGroup::new("ANY_INPUT")
        // .args(&["INLINE", "INPUT", "LIST_EMBEDDED", "VIEW_EMBEDDED"])
        // .required(true)
        // .conflicts_with("version")
        // );
        let command = command
            .no_binary_name(true)
            .disable_help_flag(true)
            .disable_version_flag(true)
            .arg(
                Arg::new("help")
                    .long("help")
                    .short('h')
                    .action(ArgAction::SetTrue)
                    .exclusive(true) // does not seem to work
            )
            .arg(
                Arg::new("version")
                    .long("version")
                    .short('V')
                    .help("Print version")
                    .action(ArgAction::SetTrue)
                    .exclusive(true) // does not seem to work
                    .conflicts_with_all([
                        "ANY_INPUT",
                        "inline",
                        "input",
                        "list_embedded",
                        "view_embedded"
                    ])
            )
            .after_help(format!(
                "{} {} embedded by {} {}",
                cpclib_basm::built_info::PKG_NAME,
                cpclib_basm::built_info::PKG_VERSION,
                built_info::PKG_NAME,
                built_info::PKG_VERSION
            ));
        Self {
            command,
            _phantom: Default::default()
        }
    }
}

impl<E: EnvEventObserver + 'static> RunnerWithClap for BasmRunner<E> {
    fn get_clap_command(&self) -> &Command {
        &self.command
    }
}

impl<E: EnvEventObserver + 'static> RunnerWithClapDerive for BasmRunner<E> {
    type Args = BasmArgs;
}

impl<E: EnvEventObserver + 'static> Runner for BasmRunner<E> {
    type EventObserver = Arc<E>;

    fn inner_run<S: AsRef<str>>(&self, itr: &[S], o: &Self::EventObserver) -> Result<(), String> {
        let itr = itr.iter().map(|s| s.as_ref()).collect_vec();
        let Some(args) = self.get_args(&itr, o)?
        else {
            return Ok(());
        };

        let start = std::time::Instant::now();

        let o = Arc::clone(o);
        let o: Arc<dyn EnvEventObserver> = o as Arc<dyn EnvEventObserver>;
        match cpclib_basm::process(&args, Arc::clone(&o)) {
            Ok((env, warnings)) => {
                for warning in warnings {
                    o.emit_stdout(&format!("{warning}\n"));
                }

                let report = env.report(&start);
                o.emit_stdout(&format!("{report}"));

                Ok(())
            },
            Err(e) => Err(format!("Error while assembling.\n{e}"))
        }
    }

    fn get_command(&self) -> &str {
        BASM_CMDS[0]
    }
}

#[cfg(test)]
mod test {
    use std::sync::Arc;

    use cpclib_common::event::CapturingObserver;
    use cpclib_runner::runner::Runner;

    #[test]
    fn test_orgams_help_flag_captured() {
        let runner = super::OrgamsRunner::default();
        let obs = CapturingObserver::new();
        let result = runner.inner_run(&["--help"], &obs);
        assert!(result.is_ok(), "help should succeed");
        assert!(
            !obs.stdout_joined().is_empty(),
            "help text should appear in observer stdout"
        );
        assert!(
            obs.get_stderr().is_empty(),
            "help should not emit to stderr"
        );
    }

    #[test]
    fn test_orgams_version_flag_captured() {
        let runner = super::OrgamsRunner::default();
        let obs = CapturingObserver::new();
        let result = runner.inner_run(&["--version"], &obs);
        assert!(result.is_ok(), "version should succeed");
        assert!(
            !obs.stdout_joined().is_empty(),
            "version string should appear in observer stdout"
        );
        assert!(
            obs.get_stderr().is_empty(),
            "version should not emit to stderr"
        );
    }

    #[test]
    fn test_orgams_invalid_arg_captured() {
        let runner = super::OrgamsRunner::default();
        let obs = CapturingObserver::new();
        let result = runner.inner_run(&["--not-a-valid-flag"], &obs);
        assert!(result.is_err(), "invalid argument should fail");
        assert!(
            !obs.get_stderr().is_empty(),
            "clap error should be emitted to observer stderr"
        );
        assert!(obs.get_stdout().is_empty(), "no stdout on arg error");
    }

    #[test]
    fn test_basm_help_flag_captured() {
        let runner = super::BasmRunner::<CapturingObserver>::default();
        let obs = Arc::new(CapturingObserver::new());
        let result = runner.inner_run(&["--help"], &obs);
        assert!(result.is_ok(), "help should succeed");
        assert!(
            !obs.stdout_joined().is_empty(),
            "help text should appear in observer stdout"
        );
        assert!(
            obs.get_stderr().is_empty(),
            "help should not emit to stderr"
        );
    }

    #[test]
    fn test_basm_version_flag_captured() {
        let runner = super::BasmRunner::<CapturingObserver>::default();
        let obs = Arc::new(CapturingObserver::new());
        let result = runner.inner_run(&["--version"], &obs);
        assert!(result.is_ok(), "version should succeed");
        assert!(
            !obs.stdout_joined().is_empty(),
            "version string should appear in observer stdout"
        );
        assert!(
            obs.get_stderr().is_empty(),
            "version should not emit to stderr"
        );
    }

    #[test]
    fn test_basm_invalid_arg_captured() {
        let runner = super::BasmRunner::<CapturingObserver>::default();
        let obs = Arc::new(CapturingObserver::new());
        let result = runner.inner_run(&["--not-a-valid-flag"], &obs);
        assert!(result.is_err(), "invalid argument should fail");
        assert!(
            !obs.get_stderr().is_empty(),
            "clap error should be emitted to observer stderr"
        );
        assert!(obs.get_stdout().is_empty(), "no stdout on arg error");
    }
}
