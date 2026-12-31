use std::fmt::Display;
#[cfg(feature = "cmdline")]
use std::io::Write;

#[cfg(feature = "cmdline")]
use cpclib_common::camino::Utf8PathBuf;
#[cfg(feature = "cmdline")]
use cpclib_common::clap::{self, Command, CommandFactory, Parser, ValueEnum};
#[cfg(feature = "cmdline")]
use cpclib_common::clap_parse_number;
#[cfg(feature = "cmdline")]
use cpclib_common::event::EventObserver;
#[cfg(feature = "cmdline")]
use fs_err::File;

#[cfg(feature = "cmdline")]
use crate::{AmsdosFile, AmsdosFileName, AmsdosHeader};

#[derive(Debug)]
pub enum HideurError {
    IoError(std::io::Error)
}

impl From<std::io::Error> for HideurError {
    fn from(value: std::io::Error) -> Self {
        Self::IoError(value)
    }
}

impl Display for HideurError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HideurError::IoError(e) => write!(f, "IO error: {e}")
        }
    }
}

/// Put an AMSDOS header in front of a file, or show the one it has
#[cfg(feature = "cmdline")]
#[derive(Parser, Debug)]
#[command(name = "hideur")]
pub struct HideurArgs {
    /// Input file to manipulate
    #[arg(value_name = "INPUT")]
    pub input: Utf8PathBuf,

    /// Show the header of the file
    #[arg(long)]
    pub info: bool,

    /// Output file to generate
    #[arg(short, long, value_name = "OUTPUT", required_unless_present = "info")]
    pub output: Option<Utf8PathBuf>,

    /// User where to put the file
    #[arg(short, long, value_name = "USER", conflicts_with = "info", value_parser = clap_parse_number::<u8>)]
    pub user: Option<u8>,

    /// File type
    #[arg(
        short = 't',
        long = "type",
        value_name = "TYPE",
        value_enum,
        ignore_case = true,
        conflicts_with = "info",
        required_unless_present = "info"
    )]
    pub file_type: Option<HideurFileType>,

    /// Execution address. Default to the load address if not specified.
    #[arg(short = 'x', long = "execution", value_name = "EXEC", conflicts_with = "info", value_parser = clap_parse_number::<u16>)]
    pub exec: Option<u16>,

    /// Loading address.
    #[arg(
        short,
        long,
        value_name = "LOAD",
        conflicts_with = "info",
        required_if_eq_any([("file_type", "2"), ("file_type", "binary")]),
        value_parser = clap_parse_number::<u16>
    )]
    pub load: Option<u16>
}

/// The types of files, by their name or their number.
#[cfg(feature = "cmdline")]
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum HideurFileType {
    #[value(alias = "0")]
    Basic,
    #[value(alias = "1")]
    Protected,
    #[value(alias = "2")]
    Binary
}

/// Build the clap Command for hideur
#[cfg(feature = "cmdline")]
pub fn hideur_build_arg_parser() -> Command {
    HideurArgs::command()
}

#[cfg(feature = "cmdline")]
pub fn hideur_handle(args: &HideurArgs, o: &dyn EventObserver) -> Result<(), HideurError> {
    // Read the input file
    let content = fs_err::read(&args.input)?;

    // Get filename and extension
    let filename = {
        let user = args.user.unwrap_or(0);
        let (filename, extension) = {
            let parts = args
                .input
                .file_name()
                .unwrap()
                .split('.')
                .collect::<Vec<_>>();
            let (filename, extension) = match parts.len() {
                1 => (parts[0].to_owned(), String::new()),
                2 => (parts[0].to_owned(), parts[1].to_owned()),
                _n => {
                    o.emit_stderr(
                        "[Warning] Filename contains several `.`. They have been all removed."
                    );
                    (
                        parts[..parts.len() - 1].join("_"),
                        parts[parts.len() - 1].to_owned()
                    )
                }
            };

            let filename = if filename.len() > 8 {
                eprintln!(
                    "[Warning] Filename is too large and has been cropped. If it is not the expected behavior provide a file with the right filename"
                );
                filename[..8].to_owned()
            }
            else {
                filename
            };

            let extension = if extension.len() > 3 {
                eprintln!(
                    "[Warning] Extension is too large and has been cropped. If it is not the expected behavior provide a file with the right extension"
                );
                extension[..3].to_owned()
            }
            else {
                extension
            };

            (filename, extension)
        };

        AmsdosFileName::new_correct_case(user, filename, extension)
            .expect("Invalid file definition")
    };

    if args.info {
        // In this branch we display information about the header
        let amsfile = AmsdosFile::from_buffer(&content);
        match amsfile.header() {
            Some(header) => {
                o.emit_stdout(&format!("{header:?}\n"));
            },
            None => {
                o.emit_stderr("This is an ASCII file\n");
            }
        }
    }
    else {
        // In this branch, we build the file with its header

        // Build the header according to the given options
        let header = match args.file_type.expect("clap wants a type without --info") {
            HideurFileType::Binary => {
                let load = args.load.expect("clap wants a load address for a binary");
                let exec = args.exec.unwrap_or(load);

                AmsdosHeader::compute_binary_header(&filename, load, exec, &content)
            },
            HideurFileType::Basic => AmsdosHeader::compute_basic_header(&filename, &content),
            HideurFileType::Protected => unimplemented!()
        };

        // Write the final file
        let mut f = File::create(
            args.output
                .as_ref()
                .expect("clap wants an output without --info")
        )?;
        f.write_all(header.as_bytes())?;
        f.write_all(&content)?;
    }
    Ok(())
}

#[cfg(all(test, feature = "cmdline"))]
mod tests {
    use super::*;

    fn parsed(line: &str) -> Result<HideurArgs, String> {
        HideurArgs::try_parse_from(line.split(' ')).map_err(|e| e.to_string())
    }

    #[test]
    fn a_type_is_a_name_in_any_case_or_a_number() {
        for (name, expected) in [
            ("0", HideurFileType::Basic),
            ("BASIC", HideurFileType::Basic),
            ("Protected", HideurFileType::Protected)
        ] {
            let args = parsed(&format!("hideur in -o out -t {name}")).unwrap();
            assert_eq!(args.file_type, Some(expected));
        }
    }

    #[test]
    fn a_binary_wants_its_load_address() {
        for name in ["2", "binary", "Binary", "BINARY"] {
            assert!(parsed(&format!("hideur in -o out -t {name}")).is_err());
            let args = parsed(&format!("hideur in -o out -t {name} -l #4000 -x 0x4003")).unwrap();
            assert_eq!((args.load, args.exec), (Some(0x4000), Some(0x4003)));
        }
        assert!(parsed("hideur in -o out -t 2 -l 0x10000").is_err());
    }

    #[test]
    fn info_goes_alone() {
        assert!(parsed("hideur in --info").is_ok());
        assert!(parsed("hideur in --info -t 0").is_err());
        assert!(parsed("hideur in").is_err());
    }
}
