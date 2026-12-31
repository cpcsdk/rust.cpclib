//! The command line of `bndbuild`.

use std::sync::LazyLock;

use clap::builder::PossibleValuesParser;
use clap::{Command, CommandFactory, Parser, ValueHint};
use clap_complete::Shell;
use cpclib_common::clap;
use cpclib_common::itertools::Itertools;

use crate::{built_info, commands_list};

static LONG_VERSION: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{}\nCompiled: {}",
        built_info::PKG_VERSION,
        built_info::BUILT_TIME_UTC
    )
});

fn commands_parser() -> PossibleValuesParser {
    PossibleValuesParser::new(commands_list().0.iter().copied())
}

fn clearable_parser() -> PossibleValuesParser {
    PossibleValuesParser::new(commands_list().1.iter().copied())
}

#[cfg(feature = "self-update")]
fn updatable_parser() -> PossibleValuesParser {
    PossibleValuesParser::new(
        commands_list()
            .1
            .iter()
            .copied()
            .chain(["self", "all", "installed"])
    )
}

/// Benediction CPC demo project builder
#[derive(Parser, Clone, Debug)]
#[command(
    name = "bndbuilder",
    author = "Krusty/Benediction",
    version = built_info::PKG_VERSION,
    long_version = LONG_VERSION.as_str(),
    before_help = "Can be used as a project builder similar to Make, but using a yaml project description, or can be used as any Benediction crossdev tool (basm, img2cpc, xfer, disc). This way only bndbuild needs to be installed.",
    after_help = format!("Compilation timestamp: {}", built_info::BUILT_TIME_UTC),
    disable_help_flag = true,
    disable_version_flag = true
)]
pub struct BndBuildArgs {
    /// Update (or install) bndbuild or a given embedded application if provided. There are specific cases: if `all` is provided, it update all applications and bndbuild itself, if `installed` is provided it update only installed applications, if `self` is provide, it updates bndbuild itself.
    #[cfg(feature = "self-update")]
    #[arg(short, long, value_name = "update", value_parser = updatable_parser(), exclusive = true)]
    pub update: Option<Option<String>>,

    /// Show the help of the given subcommand CMD.
    #[arg(
        short,
        long,
        value_name = "CMD",
        value_parser = commands_parser(),
        num_args = 0..=1,
        default_missing_value = "bndbuild"
    )]
    pub help: Option<String>,

    /// Report rule-level and basm-internal (parse/pass/save) progress as the build runs - independent of any --progress passed to a task's own basm command.
    #[arg(long)]
    pub progress: bool,

    /// Force serial (non-parallel) execution of tasks, even if parallelisation is available.
    #[cfg(feature = "rayon")]
    #[arg(long)]
    pub serial: bool,

    #[arg(
        long,
        help = format!(
            "Bypass the task file and directly execute a command along: [{}].",
            commands_list().0.iter().join(", ")
        ),
        conflicts_with_all = ["list", "init", "add"]
    )]
    pub direct: bool,

    /// Run only task #INDEX (0-based) of rule RULE, bypassing dependency resolution, up-to-date checks, and every other task the rule declares - unlike --direct, the rule's own Jinja/automatic-variable context still applies, since the whole file is loaded normally first.
    #[arg(
        long,
        value_name = "RULE:INDEX",
        conflicts_with_all = ["list", "init", "add", "direct", "watch"]
    )]
    pub only_task: Option<String>,

    /// Apply a variable expansion when using --direct (useful to use predefined variables)
    #[arg(long = "with_expansion", requires = "direct")]
    pub with_expansion: bool,

    /// Print version
    #[arg(short = 'V', long)]
    pub version: bool,

    /// Generate the graphviz representation of the selected bndbuild.yml file. If no file is provided, it prints the .dot representation. Otherwise it saves it on disc (only .dot, .png and .svg are possible. dot command MUST be installed and available in PATH)
    #[arg(long, alias = "graphviz", value_name = "dot", value_hint = ValueHint::FilePath)]
    pub dot: Option<Option<String>>,

    /// Include detailed information in the dependency graph (requires --dot)
    #[arg(long, requires = "dot")]
    pub graph_details: bool,

    /// Also include all build files referenced via bndbuild tasks in the graph (requires --dot)
    #[arg(long, requires = "dot")]
    pub dot_dependencies: bool,

    /// Hide task/command boxes from the graph, showing only file-to-file dependencies (requires --dot)
    #[arg(long, requires = "dot")]
    pub dot_no_tasks: bool,

    /// Show the file AFTER interpreting the templates
    #[arg(long, conflicts_with = "dot")]
    pub show: bool,

    /// number the lines when showing them
    #[arg(long, requires = "show")]
    pub numbered: bool,

    /// Provide the YAML file for the given project.
    #[arg(short, long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub file: Option<String>,

    /// Watch the targets and permanently rebuild them when needed.
    #[arg(short, long, conflicts_with_all = ["dot", "show"])]
    pub watch: bool,

    /// List the available targets
    #[arg(short, long, conflicts_with = "dot")]
    pub list: bool,

    /// Provide a symbol with its value (default set to 1)
    #[arg(
        short = 'D',
        long = "define",
        value_name = "DEFINE_SYMBOL",
        num_args = 1
    )]
    pub defined_symbols: Vec<String>,

    /// Clear cache folder that contains all automatically downloaded executables. Can optionally take one argument to clear the cache of the corresponding executable.
    #[arg(
        short,
        long = "clear-cache",
        alias = "clear",
        value_name = "clear",
        value_parser = clearable_parser(),
        exclusive = true
    )]
    pub clear: Option<Option<String>>,

    /// Init a new project by creating it
    #[arg(long, conflicts_with = "dot")]
    pub init: bool,

    /// Add a new basm target in an existing bndbuild.yml (or create it)
    #[arg(short, long, value_name = "add", conflicts_with = "dot")]
    pub add: Option<String>,

    /// The source files
    #[arg(short, long, value_name = "dep", requires = "add")]
    pub dep: Option<String>,

    /// The kind of command to be added in the yaml file
    #[arg(short, long, value_name = "kind", value_parser = commands_parser(), requires = "add")]
    pub kind: Option<String>,

    /// Provide the target(s) to run.
    #[arg(value_name = "TARGET", num_args = 1, conflicts_with_all = ["list", "init", "add"])]
    pub targets: Vec<String>,

    /// Generate autocompletion configuration. Optionally specify shell (bash, zsh, fish, etc.), otherwise auto-detects
    #[arg(long, value_name = "completion", value_enum)]
    pub completion: Option<Option<Shell>>,

    /// After build completes, save an HTML build-time profile to FILE.
    #[arg(
        short,
        long,
        value_name = "FILE",
        value_hint = ValueHint::FilePath,
        conflicts_with_all = ["list", "init", "clear", "dot", "show"]
    )]
    pub profile: Option<String>
}

/// Build the clap Command for bndbuild
pub fn build_args_parser() -> Command {
    BndBuildArgs::command()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(line: &str) -> Result<BndBuildArgs, String> {
        BndBuildArgs::try_parse_from(line.split(' ')).map_err(|e| e.to_string())
    }

    #[test]
    fn the_command_line_is_sound() {
        build_args_parser().debug_assert();
    }

    #[test]
    fn an_option_may_go_without_its_value() {
        assert_eq!(parsed("bndbuild").unwrap().help, None);
        assert_eq!(parsed("bndbuild -h").unwrap().help.unwrap(), "bndbuild");
        assert_eq!(parsed("bndbuild -h basm").unwrap().help.unwrap(), "basm");
        assert!(parsed("bndbuild -h nothing").is_err());

        assert_eq!(parsed("bndbuild").unwrap().clear, None);
        assert_eq!(parsed("bndbuild --clear").unwrap().clear, Some(None));
        assert_eq!(
            parsed("bndbuild --clear-cache rasm").unwrap().clear,
            Some(Some("rasm".to_owned()))
        );
        assert_eq!(parsed("bndbuild --dot").unwrap().dot, Some(None));
        assert_eq!(
            parsed("bndbuild --graphviz a.svg").unwrap().dot,
            Some(Some("a.svg".to_owned()))
        );
        assert_eq!(
            parsed("bndbuild --completion fish").unwrap().completion,
            Some(Some(Shell::Fish))
        );
    }

    #[test]
    fn a_direct_command_keeps_its_own_options() {
        let args = parsed("bndbuild --direct -- basm a.asm -o a.o --progress").unwrap();
        assert!(args.direct && !args.progress);
        assert_eq!(args.targets, ["basm", "a.asm", "-o", "a.o", "--progress"]);
        assert!(parsed("bndbuild --direct --list").is_err());
    }
}
