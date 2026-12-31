use clap::{Parser, ValueEnum};
use cpclib_common::camino::{Utf8Path, Utf8PathBuf};
use cpclib_common::clap;
use cpclib_common::clap::CommandFactory;
use cpclib_common::event::EventObserver;
use cpclib_crunchers::CompressMethod;
#[cfg(feature = "lzsa")]
use cpclib_crunchers::lzsa::LzsaVersion;
use cpclib_amsdos::AmsdosAddBehavior;
use cpclib_files::FileAndSupport;

pub mod built_info {
    include!(concat!(env!("OUT_DIR"), "/built.rs"));
}

/// Resolve a cruncher by name and run it bounded and cached - the piece of
/// this crate's logic other tools (this crate's own `size_map` CLI,
/// `cpclib-mcp`'s crunching tools) actually want to call directly.
pub mod resolve;
/// Where do the bytes go? Assemble a source and report its memory map,
/// optionally with measured crunched costs - see the module's own doc
/// comment. Used by this crate's `size_map` binary and by `cpclib-mcp`'s
/// `size_map` tool, which serializes [`sizemap::SizeMapReport`] to JSON.
pub mod sizemap;
/// Keep a native cruncher's raw `printf` out of a CLI's own stdout report -
/// see the module's own doc comment.
pub mod stdio_guard;

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
pub struct CrunchArgs {
    #[arg(short, long, help = "Cruncher of interest")]
    cruncher: Cruncher,

    #[arg(
        short,
        long,
        help = "Input file to compress. Can be a binary (my_file.o), an Amsdos file (FILE.BIN), a file in a disc (my_disc.dsk#FILE.BIN"
    )]
    input: Option<Utf8PathBuf>,

    #[arg(
        short,
        long,
        help = "Also crunch the header. This is useful for binary files where the first bytes still correspond to a valid amsdos header",
        default_value_t = false
    )]
    keep_header: bool,

    #[arg(
        short,
        long,
        help = "Compressed output file. Can be a binary, an Amsdos file, a file in a disc",
        requires = "input"
    )]
    output: Option<Utf8PathBuf>,

    #[arg(
        short = 'H',
        long,
        help = "Add a header when storing the file on the host",
        default_value_t = false
    )]
    header: bool,

    #[arg(
        short,
        long,
        help = "Show the z80 decompression source",
        default_value_t = false,
        conflicts_with = "input"
    )]
    z80: bool
}

#[derive(Debug, ValueEnum, Clone)]
pub enum Cruncher {
    #[cfg(feature = "apultra")]
    #[value(help = "Apultra (BSD 3-Clause, Emmanuel Marty 2019)")]
    Apultra,
    #[cfg(feature = "zx0")]
    #[value(help = "Backward ZX0 (BSD 3-Clause, Einar Saukas 2021)")]
    BackwardZx0,
    #[cfg(feature = "exomizer")]
    #[value(help = "Exomizer (Non-commercial license, Magnus Lind 2005)")]
    Exomizer,
    #[cfg(feature = "lz4")]
    #[value(help = "LZ4 (cpclib's own cruncher, format by Yann Collet 2011-2017)")]
    Lz4,
    #[cfg(feature = "lz48")]
    #[value(help = "LZ48 (No explicit license, Roudoudou)")]
    Lz48,
    #[cfg(feature = "lz49")]
    #[value(help = "LZ49 (No explicit license, Roudoudou)")]
    Lz49,
    #[cfg(feature = "lzsa")]
    #[value(help = "LZSA v1 (Zlib/CC0 dual, Emmanuel Marty)")]
    Lzsa1,
    #[cfg(feature = "lzsa")]
    #[value(help = "LZSA v2 (Zlib/CC0 dual, Emmanuel Marty)")]
    Lzsa2,
    #[cfg(feature = "pucrunch")]
    #[value(help = "PuCrunch (LGPL, Pasi Ojala 1997-2008)")]
    Pucrunch,
    #[cfg(feature = "shrinkler")]
    #[value(help = "Shrinkler (Custom/Proprietary, Aske Simon Christensen 1999-2020)")]
    Shrinkler,
    #[cfg(feature = "upkr")]
    #[value(help = "UPKR (Public Domain, exoticorn)")]
    Upkr,
    #[cfg(feature = "zx0")]
    #[value(help = "ZX0 (BSD 3-Clause, Einar Saukas 2021)")]
    Zx0,
    #[cfg(feature = "bzpack")]
    #[value(help = "Backward BX0 (BSD 2-Clause, Milos Bazelides 2021)")]
    BackwardBx0,
    #[cfg(feature = "bzpack")]
    #[value(help = "Backward BX2 (BSD 2-Clause, Milos Bazelides 2021)")]
    BackwardBx2,
    #[cfg(feature = "bzpack")]
    #[value(help = "Backward EF8 (BSD 2-Clause, Milos Bazelides 2021)")]
    BackwardEf8,
    #[cfg(feature = "bzpack")]
    #[value(help = "Backward LZM (BSD 2-Clause, Milos Bazelides 2021)")]
    BackwardLzm,
    #[cfg(feature = "bzpack")]
    #[value(help = "BX0 - No Z80 decompressor (BSD 2-Clause, Milos Bazelides 2021)")]
    Bx0,
    #[cfg(feature = "bzpack")]
    #[value(help = "BX2 - No Z80 decompressor (BSD 2-Clause, Milos Bazelides 2021)")]
    Bx2,
    #[cfg(feature = "bzpack")]
    #[value(help = "EF8 - No Z80 decompressor (BSD 2-Clause, Milos Bazelides 2021)")]
    Ef8,
    #[cfg(feature = "bzpack")]
    #[value(help = "LZM - No Z80 decompressor (BSD 2-Clause, Milos Bazelides 2021)")]
    Lzm
}

impl Cruncher {
    #[cfg(any(
        feature = "apultra",
        feature = "exomizer",
        feature = "lz4",
        feature = "lz48",
        feature = "lz49",
        feature = "lzsa",
        feature = "pucrunch",
        feature = "shrinkler",
        feature = "zx7",
        feature = "upkr",
        feature = "zx0",
        feature = "bzpack"
    ))]
    pub fn z80(&self) -> &Utf8Path {
        let fname: &str = match self {
            #[cfg(feature = "apultra")]
            Cruncher::Apultra => "inner://unaplib.asm",
            #[cfg(feature = "zx0")]
            Cruncher::BackwardZx0 => "inner://uncrunch/dzx0_standard_back.asm",
            #[cfg(feature = "exomizer")]
            Cruncher::Exomizer => "inner://deexo.asm",
            #[cfg(feature = "lz4")]
            Cruncher::Lz4 => "inner://lz4_docent.asm",
            #[cfg(feature = "lz48")]
            Cruncher::Lz48 => "inner://lz48decrunch.asm",
            #[cfg(feature = "lz49")]
            Cruncher::Lz49 => "inner://lz49decrunch.asm",
            #[cfg(feature = "lzsa")]
            Cruncher::Lzsa1 => "inner://unlzsa1_fast.asm",
            #[cfg(feature = "lzsa")]
            Cruncher::Lzsa2 => "inner://unlzsa1_fast.asm",
            #[cfg(feature = "pucrunch")]
            Cruncher::Pucrunch => "inner://uncrunch/pucrunch_z80.asm",
            #[cfg(feature = "shrinkler")]
            Cruncher::Shrinkler => "inner://deshrink.asm",
            #[cfg(feature = "zx0")]
            Cruncher::Zx0 => "inner://dzx0_fast.asm",
            #[cfg(feature = "upkr")]
            Cruncher::Upkr => "inner://uncrunch/upkr.asm",
            #[cfg(feature = "bzpack")]
            Cruncher::BackwardBx0 => "inner://uncrunch/bzpack_backward_bx0.asm",
            #[cfg(feature = "bzpack")]
            Cruncher::BackwardBx2 => "inner://uncrunch/bzpack_backward_bx2.asm",
            #[cfg(feature = "bzpack")]
            Cruncher::BackwardEf8 => "inner://uncrunch/bzpack_backward_ef8.asm",
            #[cfg(feature = "bzpack")]
            Cruncher::BackwardLzm => "inner://uncrunch/bzpack_backward_lzm.asm",
            #[cfg(feature = "bzpack")]
            Cruncher::Bx0 | Cruncher::Bx2 | Cruncher::Ef8 | Cruncher::Lzm => {
                panic!(
                    "No Z80 uncrunch routine available for forward bzpack formats. Use the Backward variant instead."
                )
            }
        };
        fname.into()
    }
}

pub fn command() -> clap::Command {
    CrunchArgs::command()
}

pub fn process(args: CrunchArgs, o: &dyn EventObserver) -> Result<(), String> {
    if args.z80 {
        #[cfg(not(any(
            feature = "apultra",
            feature = "exomizer",
            feature = "lz4",
            feature = "lz48",
            feature = "lz49",
            feature = "lzsa",
            feature = "pucrunch",
            feature = "shrinkler",
            feature = "zx7",
            feature = "upkr",
            feature = "zx0",
            feature = "bzpack"
        )))]
        panic!(
            "This is a bug, please report it. The z80 option should not be available if no cruncher is enabled"
        );

        #[cfg(any(
            feature = "apultra",
            feature = "exomizer",
            feature = "lz4",
            feature = "lz48",
            feature = "lz49",
            feature = "lzsa",
            feature = "pucrunch",
            feature = "shrinkler",
            feature = "zx7",
            feature = "upkr",
            feature = "zx0",
            feature = "bzpack"
        ))]
        {
            let fname = args.cruncher.z80();
            let content = cpclib_asm::file::load_file(fname, &Default::default())
                .unwrap()
                .0;
            let content = Vec::from(content);
            let content = String::from_utf8(content).unwrap();
            o.emit_stdout(&format!(
                "; Import \"{fname}\" in basm or include the following content:\n{content}"
            ));
            return Ok(());
        }
    }

    // TODO move loading code in the disc crate
    let (data, header) =
        cpclib_asm::file::load_file(args.input.as_ref().unwrap().as_path(), &Default::default())
            .map_err(|e| {
                format!(
                    "Unable to load the input file {}.\n{}",
                    args.input.unwrap(),
                    e
                )
            })
            .map_err(|e| format!("Error while loading the file. {e}"))?;

    // keep header if needed
    let data = if args.keep_header {
        if let Some(header) = header {
            let mut header = header.as_bytes().to_vec();
            let data: Vec<u8> = data.into();
            header.extend_from_slice(&data);
            header
        }
        else {
            o.emit_stderr("There is no header in the input file");
            data.into()
        }
    }
    else {
        data.into()
    };

    // TODO eventually get additional options to properly parametrize them
    let cruncher: CompressMethod = match args.cruncher {
        #[cfg(feature = "apultra")]
        Cruncher::Apultra => CompressMethod::Apultra,
        #[cfg(feature = "exomizer")]
        Cruncher::Exomizer => CompressMethod::Exomizer,
        #[cfg(feature = "lz4")]
        Cruncher::Lz4 => CompressMethod::Lz4,
        #[cfg(feature = "lz48")]
        Cruncher::Lz48 => CompressMethod::Lz48,
        #[cfg(feature = "lz49")]
        Cruncher::Lz49 => CompressMethod::Lz49,
        #[cfg(feature = "lzsa")]
        Cruncher::Lzsa1 => CompressMethod::Lzsa(LzsaVersion::V1, None),
        #[cfg(feature = "lzsa")]
        Cruncher::Lzsa2 => CompressMethod::Lzsa(LzsaVersion::V1, None),
        #[cfg(feature = "pucrunch")]
        Cruncher::Pucrunch => CompressMethod::Pucrunch,
        #[cfg(feature = "shrinkler")]
        Cruncher::Shrinkler => CompressMethod::Shrinkler(Default::default()),
        #[cfg(feature = "zx0")]
        Cruncher::Zx0 => CompressMethod::Zx0,
        #[cfg(feature = "upkr")]
        Cruncher::Upkr => CompressMethod::Upkr,
        #[cfg(feature = "zx0")]
        Cruncher::BackwardZx0 => CompressMethod::BackwardZx0,
        #[cfg(feature = "bzpack")]
        Cruncher::Lzm => CompressMethod::Lzm,
        #[cfg(feature = "bzpack")]
        Cruncher::BackwardLzm => CompressMethod::BackwardLzm,
        #[cfg(feature = "bzpack")]
        Cruncher::Ef8 => CompressMethod::Ef8,
        #[cfg(feature = "bzpack")]
        Cruncher::BackwardEf8 => CompressMethod::BackwardEf8,
        #[cfg(feature = "bzpack")]
        Cruncher::Bx0 => CompressMethod::Bx0,
        #[cfg(feature = "bzpack")]
        Cruncher::BackwardBx0 => CompressMethod::BackwardBx0,
        #[cfg(feature = "bzpack")]
        Cruncher::Bx2 => CompressMethod::Bx2,
        #[cfg(feature = "bzpack")]
        Cruncher::BackwardBx2 => CompressMethod::BackwardBx2
    };

    let crunched = cruncher
        .compress(&data)
        .map_err(|_e| "Error when crunching file.".to_string())?;

    let file_and_support = FileAndSupport::new_auto(args.output.unwrap(), args.header);

    file_and_support
        .save(
            &crunched,
            Some(0xC000),
            None,
            Some(AmsdosAddBehavior::ReplaceAndEraseIfPresent)
        )
        .map_err(|e| format!("Error when saving the file. {e}"))?;

    Ok(())
}
