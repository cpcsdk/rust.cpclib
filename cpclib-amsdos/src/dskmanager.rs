//! The `dskmanager` command.

use std::io::{Read, Write};

use cpclib_common::camino::Utf8PathBuf;
use cpclib_common::clap::{self, Args, Command, CommandFactory, Parser, Subcommand, ValueEnum};
use cpclib_common::clap_parse_number;
use cpclib_common::event::EventObserver;
use cpclib_disc::edsk::Head;
use cpclib_disc::{AnyDisc, open_disc};
use custom_error::custom_error;
use fs_err::File;

use crate::*;

custom_error! {pub DskManagerError
    IOError{source: std::io::Error} = "IO error: {source}.",
    AnyError{msg: String} = "{msg}",
    DiscConfigError{source: cpclib_disc::cfg::DiscConfigError} = "Disc configuration: {source}",
}

impl From<AmsdosError> for DskManagerError {
    fn from(value: AmsdosError) -> Self {
        DskManagerError::AnyError {
            msg: format!("Amsdos error: {value}")
        }
    }
}

#[cfg(feature = "hfe")]
const DISCS: &str = "DSK or HFE";
#[cfg(not(feature = "hfe"))]
const DISCS: &str = "DSK";

/// The command line of `dskmanager`.
#[derive(Parser, Debug)]
#[command(
    name = "disc_manager",
    about = format!("Manipulate {DISCS} files"),
    author = "Krusty/Benediction",
    after_help = "Pale buggy copy of an old Ramlaid's tool"
)]
pub struct DskManagerArgs {
    #[arg(value_name = "DSK_FILE", help = format!("{DISCS} file to manipulate"))]
    pub dsk: String,

    #[command(subcommand)]
    pub command: Option<DskManagerCommand>
}

#[derive(Subcommand, Debug)]
pub enum DskManagerCommand {
    /// Format a dsk
    Format(FormatArgs),
    /// Manipulate the catalog. Can only works for DSK having a Track 0 compatible with Amsdos
    Catalog(CatalogArgs),
    /// Retrieve files for the disc in the Amsdos way
    Get(GetArgs),
    /// Add files in the disc in an Amsdos way
    Add(AddArgs),
    /// Add files in the disc in a sectorial way
    Put(PutArgs)
}

#[derive(Args, Debug)]
#[group(id = "command", multiple = false)]
pub struct FormatArgs {
    /// Provide a file that describes the format of the disc
    #[arg(short = 'd', long = "description", value_name = "FORMAT_FILE")]
    pub description: Option<String>,

    /// Provide the name of a format that can be used
    #[arg(short, long, value_name = "FORMAT_NAME", value_enum)]
    pub format: Option<FormatName>
}

/// The formats known by their name.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatName {
    Data,
    Data42,
    #[value(name = "data-ds")]
    DataDoubleSided,
    #[value(name = "data42-ds")]
    Data42DoubleSided
}

/// The side of the disc a command works on.
#[derive(Args, Debug)]
pub struct SideArg {
    /// The side of the disc to work with: 0 or A (default), 1 or B (double sided discs only)
    #[arg(
        long,
        value_name = "DISC_SIDE",
        value_enum,
        ignore_case = true,
        default_value = "0"
    )]
    pub side: DiscSide
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscSide {
    #[value(name = "0", alias = "a")]
    A,
    #[value(name = "1", alias = "b")]
    B
}

#[derive(Args, Debug)]
pub struct CatalogArgs {
    #[command(flatten)]
    pub side: SideArg,

    #[command(flatten)]
    pub action: CatalogAction
}

/// What to do with the catalog: one of these.
#[derive(Args, Debug)]
#[group(id = "command", required = true, multiple = false)]
pub struct CatalogAction {
    /// Import an existing catalog in the dsk. All entries are thus erased
    #[arg(short, long, value_name = "IMPORT")]
    pub import: Option<String>,

    /// Export the catalog in a specific file
    #[arg(short, long, value_name = "EXPORT")]
    pub export: Option<String>,

    /// Display the catalog on screen
    #[arg(short, long)]
    pub list: bool,

    /// [unimplemented] Display the catart version
    #[arg(long)]
    pub catart: bool
}

#[derive(Args, Debug)]
pub struct GetArgs {
    #[command(flatten)]
    pub side: SideArg,

    /// Do not store the header of the file
    #[arg(long = "no-header")]
    pub no_header: bool,

    /// The files to retrieve
    #[arg(
        value_name = "OUTPUT_FILES",
        required = true,
        num_args = 1,
        allow_hyphen_values = true
    )]
    pub files: Vec<String>
}

#[derive(Args, Debug)]
pub struct AddArgs {
    #[command(flatten)]
    pub side: SideArg,

    /// Completely ignore header aspect. If it is present it will be an amsdos file. If it is absent, it will be an ascii file.
    #[arg(short, long)]
    pub ascii: bool,

    /// Indicates if the files are system files
    #[arg(short, long)]
    pub system: bool,

    /// Indicates if the files are read only
    #[arg(short, long = "read_only")]
    pub read_only: bool,

    /// [unimplemented] Uses the same strategy as amsdos when adding a file: add .???, delete .BAK, rename other as .BAK, rename .??? with real extension
    #[arg(long)]
    pub secure: bool,

    /// The files to add. They MUST have a header if they are BINARY or BASIC files. Otherwise, they are considered to be ASCII files.
    #[arg(
        value_name = "INPUT_FILES",
        required = true,
        num_args = 1,
        allow_hyphen_values = true
    )]
    pub files: Vec<Utf8PathBuf>
}

#[derive(Args, Debug)]
pub struct PutArgs {
    /// The track of interest
    #[arg(short = 'a', value_name = "TRACK", value_parser = clap_parse_number::<u8>)]
    pub track: u8,

    /// The sector of interest
    #[arg(short = 'o', value_name = "SECTOR", value_parser = clap_parse_number::<u8>)]
    pub sector: u8,

    /// The head of interest
    #[arg(short = 'p', value_name = "SIDE", value_parser = clap_parse_number::<u8>)]
    pub side: u8,

    /// The path to the z80 files that will contains all the import information
    #[arg(short = 'z', value_name = "Z80_EXPORT")]
    pub z80_export: Option<String>,

    /// The ordered list of files to import in the dsk
    #[arg(value_name = "FILES", required = true, num_args = 1, last = true)]
    pub files: Vec<String>
}

pub fn dsk_manager_handle(
    args: &DskManagerArgs,
    o: &dyn EventObserver
) -> Result<(), DskManagerError> {
    use cpclib_common::camino::Utf8Path;

    let dsk_fname = &args.dsk;
    let behavior = AmsdosAddBehavior::ReplaceIfPresent;

    // Manipulate the catalog of a disc
    if let Some(DskManagerCommand::Catalog(sub)) = &args.command {
        let mut dsk = open_disc(dsk_fname, true)
            .unwrap_or_else(|_| panic!("Unable to open the file {dsk_fname}"));
        let head = cmdline_head(&sub.side, &dsk)?;

        // Import the catalog from one file in one existing disc
        if let Some(fname) = &sub.action.import {
            let mut f = File::open(fname)?;
            let mut bytes = Vec::new();
            let size = f.read_to_end(&mut bytes)?;

            if size != 64 * 32 {
                o.emit_stderr(&format!(
                    "Catalog size uses {} bytes whereas it should be {}",
                    size,
                    64 * 32
                ));
            }

            for idx in 0..4 {
                let mut sector = dsk.sector_mut(head, 0, idx + 0xc1).expect("Wrong format");
                let idx = idx as usize;
                sector
                    .set_values(&bytes[idx * 512..(idx + 1) * 512])
                    .unwrap();
            }

            dsk.save(dsk_fname)
            .map_err(|e| DskManagerError::AnyError { msg: e })?;

        /*
            // TODO find why this method DOES NOT WORK
                // Generate the entry for this catart
               let  entries = AmsdosEntries::from_slice(&bytes);

               // And inject it in the disc
               let mut manager = AmsdosManager::new_from_disc(dsk, 0);
               manager.set_catalog(&entries);

               let copy = manager.catalog();
               assert_eq!(
                   copy,
                   entries
               );
               manager.dsk_mut().save(dsk_fname)?;
        */
        // override the disc
        }
        // Export the catalog of an existing disc in a file
        else if let Some(fname) = &sub.action.export {
            o.emit_stderr("WIP - We assume the format of the Track 0 is similar to Amsdos one");

            let manager = AmsdosManagerNonMut::new_from_disc(&dsk, head);
            let bytes = manager.catalog()?.as_bytes();
            let mut f = File::create(fname)?;
            f.write_all(&bytes)?;
        } else {
            let manager = AmsdosManagerNonMut::new_from_disc(&dsk, head);
            let catalog = manager.catalog()?;
            let entries = catalog.visible_entries().collect::<Vec<_>>();
            // TODO manage files instead of entries
            o.emit_stdout(&format!("Dsk {} -- {} files", dsk_fname, entries.len()));
            for entry in &entries {
                o.emit_stdout(&format!("{entry}"));
            }
        }
    }
    else if let Some(DskManagerCommand::Put(sub)) = &args.command {
        use cpclib_tokens::{Listing, builder};

        // Add files in a sectorial way
        let mut track = sub.track;
        let mut sector = sub.sector;
        let mut head = sub.side;

        let mut dsk = open_disc(dsk_fname, true)
            .unwrap_or_else(|_| panic!("Unable to open the file {dsk_fname}"));

        let mut listing = Listing::new();
        for file in &sub.files {
            // get the file
            let mut f = File::open(file)?;
            let mut content = Vec::new();
            f.read_to_end(&mut content)?;

            let next_position = dsk
                .add_file_sequentially(head, track, sector, &content)
                .unwrap_or_else(|_| panic!("Unable to add {file}"));

            let base_label = Utf8Path::new(file).file_name().unwrap().replace('.', "_");
            listing.add(builder::equ(format!("{}_head", base_label), head));
            listing.add(builder::equ(format!("{}_track", base_label), track));
            listing.add(builder::equ(format!("{}_sector", base_label), sector));

            head = next_position.0;
            track = next_position.1;
            sector = next_position.2;
        }
    }
    else if let Some(DskManagerCommand::Get(sub)) = &args.command {
        let disc = open_disc(dsk_fname, true)
            .unwrap_or_else(|_| panic!("Unable to open the file {dsk_fname}"));
        let head = cmdline_head(&sub.side, &disc)?;

        for filename in &sub.files {
            let ams_filename = AmsdosFileName::try_from(filename)?;
            let file = disc.get_amsdos_file(head, ams_filename)?;

            if let Some(file) = file {
                // filename do not contain user
                if sub.no_header {
                    fs_err::write(ams_filename.filename(), file.content())?;
                }
                else {
                    fs_err::write(ams_filename.filename(), file.header_and_content())?;
                }
            }
            else {
                return Err(DskManagerError::AnyError {
                    msg: format!("missing {filename}")
                });
            }
        }
    }
    else if let Some(DskManagerCommand::Add(sub)) = &args.command {
        // Add files in an Amsdos compatible disc

        // Get the input dsk
        let mut disc = open_disc(dsk_fname, true)
            .unwrap_or_else(|_| panic!("Unable to open the file {dsk_fname}"));

        // Get the common parameters
        let is_system = sub.system;
        let is_read_only = sub.read_only;
        let head = cmdline_head(&sub.side, &disc)?;

        // loop over all the files to add them
        for fname in &sub.files {
            if sub.ascii {
                let (ams_file, ams_filename) =
                    AmsdosFile::open_valid_ascii(fname).expect("Error when reading the ascii file");
                disc.add_ascii_file(
                    &ams_file,
                    &ams_filename,
                    head,
                    is_system,
                    is_read_only,
                    behavior
                )
                .unwrap();
            }
            else {
                let ams_file = match AmsdosFile::open_valid(fname) {
                    Ok(mut ams_file) => {
                        let amsdos_fname = ams_file.amsdos_filename().expect("There is a bug here");

                        if amsdos_fname.is_err() || !amsdos_fname.unwrap().is_valid() {
                            // the amsdos header is crappy and does not handle properly the name. Probably because it comes from orgams ;)
                            // then we try to replace it by the file name
                            o.emit_stderr(
                                "AMSDOS filename is invalid. We try to use the PC filename"
                            );

                            let pc_fname = fname.file_name().unwrap().to_ascii_uppercase();
                            let mut pc_fname = pc_fname.split(".");
                            let mut header = ams_file.header().expect("Need to handle ASCII files");
                            let new_amsdos_fname = AmsdosFileName::new_correct_case(
                                0,
                                pc_fname.next().unwrap(),
                                pc_fname.next().unwrap_or_default()
                            )?;
                            assert!(pc_fname.next().is_none());

                            header.set_amsdos_filename(&new_amsdos_fname);
                            header.update_checksum();

                            // replace the header with the modified filename
                            let content = ams_file.content();
                            ams_file = AmsdosFile::from_header_and_buffer(header, content)?;
                        }

                        assert!(
                            ams_file.amsdos_filename().unwrap()?.is_valid(),
                            "Invalid amsdos filename ! {:?}",
                            ams_file.amsdos_filename().unwrap()
                        );
                        o.emit_stdout(&format!("{:?} added", ams_file.amsdos_filename()));
                        ams_file
                    },
                    Err(e) => {
                        panic!("Unable to load {fname}: {e:?}");
                    }
                };

                disc.add_amsdos_file(&ams_file, head, is_system, is_read_only, behavior)
                    .unwrap();
            }
        }

        // Save the dsk on disc
        disc.save(dsk_fname)
            .map_err(|e| DskManagerError::AnyError { msg: e })?;
    }
    else if let Some(DskManagerCommand::Format(sub)) = &args.command {
        // Manage the formating of a disc
        use cpclib_disc::cfg::DiscConfig;

        // Retrieve the format description
        // fallback to standard data
        let cfg = if let Some(desc_fname) = &sub.description {
            cpclib_disc::cfg::DiscConfig::new(desc_fname)?
        }
        else if let Some(desc) = sub.format {
            match desc {
                FormatName::Data42 => DiscConfig::single_head_data42_format(),
                FormatName::Data => DiscConfig::single_head_data_format(),
                FormatName::Data42DoubleSided => DiscConfig::double_head_data42_format(),
                FormatName::DataDoubleSided => DiscConfig::double_head_data_format()
            }
        }
        else {
            DiscConfig::single_head_data_format()
        };

        // Make the dsk based on the format
        let dsk = cpclib_disc::builder::build_edsk_from_cfg(&cfg);
        dsk.save(dsk_fname)
            .map_err(|e| DskManagerError::AnyError { msg: e })?;
    }
    else {
        o.emit_stderr("Missing command\n");
    }

    Ok(())
}

/// The head asked with `--side`, checked against the disc
fn cmdline_head(side: &SideArg, disc: &AnyDisc) -> Result<Head, DskManagerError> {
    let side = match side.side {
        DiscSide::A => 0,
        DiscSide::B => 1
    };
    disc.head_for_side(side)
        .map_err(|msg| DskManagerError::AnyError { msg })
}

/// Build the clap Command for dskmanager
pub fn dsk_manager_build_arg_parser() -> Command {
    DskManagerArgs::command()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(line: &str) -> Result<DskManagerCommand, String> {
        DskManagerArgs::try_parse_from(line.split(' '))
            .map(|args| args.command.unwrap())
            .map_err(|e| e.to_string())
    }

    #[test]
    fn the_command_line_is_sound() {
        DskManagerArgs::command().debug_assert();
    }

    #[test]
    fn a_side_is_a_number_or_a_letter() {
        for (side, expected) in [("0", DiscSide::A), ("A", DiscSide::A), ("b", DiscSide::B)] {
            match parsed(&format!("dsk a.dsk get --side {side} A.BIN B.BIN")) {
                Ok(DskManagerCommand::Get(get)) => {
                    assert_eq!(get.side.side, expected);
                    assert_eq!(get.files, ["A.BIN", "B.BIN"]);
                },
                other => panic!("{side}: {other:?}")
            }
        }
        assert!(parsed("dsk a.dsk get --side 2 A.BIN").is_err());
    }

    #[test]
    fn the_catalog_wants_one_action() {
        assert!(parsed("dsk a.dsk catalog --list").is_ok());
        assert!(parsed("dsk a.dsk catalog").is_err());
        assert!(parsed("dsk a.dsk catalog --list --import x").is_err());
    }

    #[test]
    fn put_goes_without_its_export() {
        match parsed("dsk a.dsk put -a 0x10 -o &C1 -p 0 -- a b") {
            Ok(DskManagerCommand::Put(put)) => {
                assert_eq!((put.track, put.sector, put.side), (0x10, 0xC1, 0));
                assert_eq!(put.z80_export, None);
            },
            other => panic!("{other:?}")
        }
    }
}
