//! The command line of `cpcc`

use std::io::IsTerminal;

use camino::Utf8PathBuf;
use clap::Parser;

use crate::{Error, Options, build, preprocess_only};

/// C compiler for the Amstrad CPC
#[derive(Parser, Debug)]
#[command(name = "cpcc", version)]
pub struct Args {
    /// The C files of the program
    #[arg(required = true)]
    pub inputs: Vec<Utf8PathBuf>,

    /// What to build: a .sna, a .dsk, a .bin or only the .asm
    #[arg(short, long, required_unless_present = "preprocess")]
    pub output: Option<Utf8PathBuf>,

    /// Another directory for the #include and #include_asm
    #[arg(short = 'I', long = "include")]
    pub include_dirs: Vec<Utf8PathBuf>,

    /// Define a macro
    #[arg(short = 'D', long = "define", value_name = "NAME[=VALUE]")]
    pub defines: Vec<String>,

    /// Only show the result of the preprocessor
    #[arg(short = 'E')]
    pub preprocess: bool,

    /// Address of the program (0x4000, &4000, #4000)
    #[arg(long, default_value = "0x4000", value_parser = parse_address)]
    pub org: u16,

    /// Do not apply the peephole rules, nor evaluate calls while compiling
    #[arg(long)]
    pub no_opt: bool
}

fn parse_address(text: &str) -> Result<u16, String> {
    let hexadecimal = ["0x", "&", "#", "$"]
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix));
    match hexadecimal {
        Some(digits) => u16::from_str_radix(digits, 16),
        None => text.parse()
    }
    .map_err(|_| "this is not a 16-bit address".to_owned())
}

/// What a command has to say
#[derive(Debug, Default)]
pub struct Said {
    pub output: String,
    pub warnings: Vec<String>
}

/// Do what the command line asks, without printing anything
pub fn execute(args: Args, colour: bool) -> Result<Said, Error> {
    let options = Options {
        inputs: args.inputs,
        include_dirs: args.include_dirs,
        defines: args.defines,
        org: args.org,
        optimise: !args.no_opt,
        evaluate: !args.no_opt,
        colour
    };
    if args.preprocess {
        return Ok(Said {
            output: preprocess_only(&options)?,
            warnings: Vec::new()
        });
    }
    let output = args.output.expect("clap has checked it");
    Ok(Said {
        output: String::new(),
        warnings: build(&options, &output)?.warnings
    })
}

pub fn run(args: Args) -> Result<(), Error> {
    let said = execute(args, std::io::stderr().is_terminal())?;
    print!("{}", said.output);
    for warning in said.warnings {
        eprint!("{warning}");
    }
    Ok(())
}
