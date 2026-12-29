use std::fmt::Display;
use std::io;
use std::io::Write;
use std::ops::Deref;
use std::str::FromStr;
use std::sync::{Arc, LazyLock};

use cpclib_asm::AssemblingOptionFlags;
use cpclib_asm::assembler::file::get_filename_to_read;
use cpclib_asm::assembler::listing_output::{
    DEFAULT_LISTING_LINE_TEMPLATE, ListingAddressRadix, ListingOutputFormat, ListingOutputKind,
    ListingSourceFileOutputMode
};
use cpclib_asm::preamble::file::read_source;
use cpclib_asm::preamble::symbols_output::SymbolOutputFormat;
use cpclib_asm::preamble::*;
use cpclib_asm::progress::{Progress, normalize};
use cpclib_common::camino::Utf8Path;
use cpclib_common::clap;
use cpclib_common::clap::builder::{PossibleValue, PossibleValuesParser};
use cpclib_common::clap::{Arg, ArgAction, ArgGroup, ArgMatches, Command, ValueHint};
use cpclib_common::itertools::Itertools;
use cpclib_common::winnow::Parser;
use cpclib_common::winnow::combinator::alt;
use cpclib_amsdos::{AmsdosError, AmsdosFile, AmsdosFileName, AmsdosHeader};
use cpclib_disc::disc::Disc;
use cpclib_amsdos::AmsdosDisc as _;
use cpclib_disc::edsk::Head;
use cpclib_disc::open_disc;
#[cfg(feature = "xferlib")]
use cpclib_xfer::CpcXfer;
use enumflags2::BitFlags;
use file::AnyFileNameOwned;
use fs_err::File;

use crate::embedded::EmbeddedFiles;

pub mod built_info {
    include!(concat!(env!("OUT_DIR"), "/built.rs"));
}

impl From<Box<AssemblerError>> for BasmError {
    fn from(error: Box<AssemblerError>) -> Self {
        BasmError::AssemblerError { error }
    }
}

#[derive(Debug)]
pub enum BasmError {
    //#[fail(display = "IO error: {}", io)]
    Io {
        io: io::Error,
        ctx: String
    },

    // #[fail(display = "Assembling error: {}", error)]
    AssemblerError {
        error: Box<AssemblerError>
    },
    ErrorWithListing {
        error: Box<BasmError>,
        listing: Box<LocatedListing>
    },

    // #[fail(display = "Invalid Amsdos filename: {}", filename)]
    InvalidAmsdosFilename {
        filename: String
    },

    // #[fail(display = "{} is not a valid directory.", path)]
    NotAValidDirectory {
        path: String
    },

    //  #[fail(display = "{} is not a valid file.", file)]
    NotAValidFile {
        file: String
    },

    ListingGeneration {
        msg: String
    },

    InvalidSymbolFile {
        msg: String
    },

    InvalidArgument(String),
    AmsdosError(AmsdosError)
}

impl Display for BasmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BasmError::AmsdosError(e) => write!(f, "AmsdosError {e}"),
            BasmError::Io { io, ctx } => write!(f, "IO Error when {ctx}: {io}"),
            BasmError::AssemblerError { error } => write!(f, "Assembling error:\n{error}"),
            BasmError::InvalidAmsdosFilename { filename } => {
                write!(f, "Invalid Amsdos filename: {filename}")
            },
            BasmError::NotAValidDirectory { path } => {
                write!(f, "{path} is not a valid directory.")
            },
            BasmError::NotAValidFile { file } => write!(f, "{file} is not a valid file."),

            BasmError::ListingGeneration { msg } => {
                write!(f, "Error when generating the symbol table: {msg}")
            },

            BasmError::InvalidSymbolFile { msg } => {
                write!(f, "Error when reading the symbol table: {msg}")
            },

            BasmError::InvalidArgument(msg) => {
                write!(f, "Invalid argument: {msg}")
            },
            BasmError::ErrorWithListing { error, listing: _ } => error.fmt(f)
        }
    }
}

impl From<AssemblerError> for BasmError {
    fn from(error: AssemblerError) -> Self {
        BasmError::AssemblerError {
            error: Box::new(error)
        }
    }
}

impl From<Box<AmsdosError>> for BasmError {
    fn from(value: Box<AmsdosError>) -> Self {
        BasmError::AmsdosError(*value)
    }
}

impl From<AmsdosError> for BasmError {
    fn from(value: AmsdosError) -> Self {
        BasmError::AmsdosError(value)
    }
}

/// Collect every `--disable-warning <category>` value into a `BitFlags` -
/// shared by `parse` (needs it for `ParserOptions`, since `FakeInstruction`/
/// `RedundantAccumulatorPrefix` are detected in the parser itself) and
/// `assemble` (needs it for `AssemblingOptions`, for `OverrideMemory`/
/// `Overflow` - only known at real assemble time).
fn disabled_warning_categories_from_matches(matches: &ArgMatches) -> BitFlags<WarningCategory> {
    let mut disabled = BitFlags::empty();
    if let Some(categories) = matches.get_many::<String>("DISABLE_WARNING_CATEGORY") {
        for category in categories {
            let category = match category.as_str() {
                "fake-instruction" => WarningCategory::FakeInstruction,
                "redundant-accumulator-prefix" => WarningCategory::RedundantAccumulatorPrefix,
                "override-memory" => WarningCategory::OverrideMemory,
                "overflow" => WarningCategory::Overflow,
                "real-value-truncated" => WarningCategory::PrecisionLoss,
                _ => unreachable!("value_parser restricts this to the five known categories")
            };
            disabled.insert(category);
        }
    }
    disabled
}

/// Parse the given code.
/// TODO read options to configure the search path
pub fn parse(matches: &ArgMatches) -> Result<(LocatedListing, ParserOptions), BasmError> {
    let inline_fname = "<inline code>";
    let filename = matches
        .get_one::<String>("INPUT")
        .map(AsRef::as_ref)
        .unwrap_or(inline_fname);

    let show_progress = matches.get_flag("PROGRESS");

    // prepare the context for the included directories
    let mut options = ParserOptions::default();
    options.set_dotted_directives(matches.get_flag("DOTTED_DIRECTIVES"));
    options.show_progress = show_progress;
    options.set_disabled_warning_categories(disabled_warning_categories_from_matches(matches));

    if matches.get_flag("ORGAMS") {
        options.set_flavor(AssemblerFlavor::Orgams);
    }

    // The working directory is *a* search path, not a required one - the
    // file's own directory and every `-I` are added just below. A process can
    // legitimately have no valid working directory: `bndbuild` chdirs into a
    // build file's directory (`BndBuilder::from_path`), and if that directory
    // is later removed or renamed, `current_dir` fails for every call after
    // it. Panicking there took down whatever asked to assemble - in the LSP,
    // any assemble at all from that point on.
    if let Ok(cwd) = std::env::current_dir() {
        options.add_search_path(cwd)?;
    }
    let _ = options.add_search_path_from_file(filename); // we ignore the potential error
    if let Some(directories) = matches.get_many::<String>("INCLUDE_DIRECTORIES") {
        for directory in directories {
            if !Utf8Path::new(directory).is_dir() {
                return Err(BasmError::NotAValidDirectory {
                    path: directory.to_owned()
                });
            }
            options.add_search_path(directory)?;
        }
    }

    let mut builder = options.clone().context_builder();

    // get the source code if any
    let (builder, code) = if matches.contains_id("INPUT") {
        builder = builder.set_current_filename(filename);
        let fname = get_filename_to_read(filename, &options, None)?;

        let src = read_source(fname, &options)?;
        (builder, src)
    }
    else if let Some(code) = matches.get_one::<String>("INLINE") {
        (builder.set_context_name("INLINED CODE"), format!(" {code}"))
    }
    else {
        return Err(BasmError::InvalidArgument(
            "No code provided to assemble".to_owned()
        ));
    };

    let fname = builder
        .current_filename()
        .map(normalize)
        .unwrap_or_else(|| builder.context_name().unwrap())
        .to_owned();

    let show_progress = options.show_progress || cpclib_asm::progress::has_progress_sink();

    if show_progress {
        Progress::instance().add_parse(&fname);
    };

    let res = crate::parse_z80_with_context_builder(code, builder)
        .map_err(|e| BasmError::from(e.render()));

    if show_progress {
        Progress::instance().remove_parse(&fname);
    };

    Ok((res?, options))
}

/// Assemble the given code
/// TODO use options to configure the base symbole table
pub fn assemble(
    matches: &ArgMatches,
    listing: &LocatedListing,
    parse_options: ParserOptions,
    o: Arc<dyn EnvEventObserver>
) -> Result<Env, BasmError> {
    let _show_progress = matches.get_flag("PROGRESS");

    let mut assemble_options = AssemblingOptions::default();

    assemble_options.set_case_sensitive(!matches.get_flag("CASE_INSENSITIVE"));
    if matches.get_flag("DISABLE_WARNINGS") {
        assemble_options.disable_warnings();
    }
    for category in disabled_warning_categories_from_matches(matches).iter() {
        assemble_options.disable_warning_category(category);
    }

    assemble_options.set_force_void(!matches.get_flag("NO_FORCED_VOID"));
    assemble_options.set_debug(matches.get_flag("DEBUG"));
    assemble_options.set_forbid_memory_override(matches.get_flag("FORBID_MEMORY_OVERRIDE"));
    let dry_run = matches.get_flag("DRY_RUN");
    assemble_options.set_dry_run(dry_run);

    assemble_options.set_double_sided_disc(matches.get_flag("DOUBLE_SIDED_DISC"));

    if matches.get_flag("OVERRIDE") {
        assemble_options
            .set_save_behavior(cpclib_amsdos::AmsdosAddBehavior::ReplaceAndEraseIfPresent);
    }
    else if matches.get_flag("BACKUP") {
        assemble_options.set_save_behavior(cpclib_amsdos::AmsdosAddBehavior::BackupIfPresent);
    }
    else {
        assemble_options.set_save_behavior(cpclib_amsdos::AmsdosAddBehavior::FailIfPresent);
    }

    if let Some(chunks) = matches.get_many::<String>("NO_SNA_CHUNK") {
        for chunk in chunks {
            let flag = AssemblingOptionFlags::from_chunk(chunk).unwrap();
            assemble_options.set_flag(flag, false);
        }
    }

    assemble_options.set_flag(
        AssemblingOptionFlags::RemuInFile,
        matches.get_one::<String>("REMU_OUTPUT").is_some()
    );
    assemble_options.set_flag(
        AssemblingOptionFlags::WabpInFile,
        matches.get_one::<String>("WABP_OUTPUT").is_some()
    );
    assemble_options.set_flag(
        AssemblingOptionFlags::BreakpointAsOpcode,
        matches.get_flag("BREAKPOINT_AS_OPCODES")
    );
    assemble_options.set_flag(AssemblingOptionFlags::BrkLabels, !matches.get_flag("NO_BRK_LABELS"));

    // TODO add symbols if any
    if let Some(files) = matches.get_many::<String>("LOAD_SYMBOLS") {
        for path in files {
            let file = Utf8Path::new(path);
            if !file.is_file() {
                return Err(BasmError::NotAValidFile {
                    file: path.to_owned()
                });
            }

            let content = file::read_source(file, &parse_options)?;
            let builder = ParserContextBuilder::default().set_state(ParsingState::SymbolsLimited);
            let listing = parse_z80_with_context_builder(&content, builder)?;
            for token in listing.iter() {
                if token.is_equ() {
                    let symbol = token.equ_symbol();
                    let value = token
                        .equ_value()
                        .eval()
                        .map_err(|e| {
                            let _span = token.possible_span().unwrap();
                            let span = token.possible_span().unwrap();
                            Box::new(e.locate(span.clone()))
                        })
                        .map_err(|e| BasmError::InvalidSymbolFile { msg: e.to_string() })?;

                    assemble_options
                        .symbols_mut()
                        .assign_symbol_to_value(symbol, value)
                        .map_err(|e| {
                            let span = token.possible_span().unwrap();
                            let e: AssemblerError = e.into();
                            e.locate(span.clone())
                        })
                        .map_err(|e| BasmError::InvalidSymbolFile { msg: e.to_string() })?;
                }
            }
        }
    }

    // Get the variables definition
    if let Some(definitions) = matches.get_many::<String>("DEFINE_SYMBOL") {
        for definition in definitions {
            let (symbol, value) = {
                match definition.split_once("=") {
                    Some((symbol, value)) => (symbol, value),
                    None => (definition.as_str(), "1")
                }
            };

            let ctx = ParserOptions::default()
                .context_builder()
                .set_context_name("BASM OPTIONS")
                .build(value);

            let span = Z80Span::new_extra(value, &ctx);

            let value = if let Ok(value) = alt((string_expr, parse_value))
                .parse(span.into())
                .map_err(|_e| BasmError::InvalidArgument(format!(" unable to parse the constant definition.\nBe sure numbers are properly encoded or strings have quote escaped when launched from a shell.\n{definition}"))) {


                let value = value.eval()?;
                assemble_options
                    .symbols_mut()
                    .assign_symbol_to_value(symbol, value.clone())
                    .map_err(|_e| BasmError::InvalidArgument(definition.to_string()))?;
                value
            } else {
                ExprResult::String(value.into())
            };

            o.emit_stdout(&format!("Assigned {value} to {symbol}"));
        }
    }

    if let Some(dest) = matches.get_one::<String>("LISTING_OUTPUT")
        && !dry_run
    {
        let mut listing_format = listing_format_from_matches(matches)?;
        if listing_output_uses_html(dest) {
            listing_format.output_kind = ListingOutputKind::Html;
        }
        if dest == "-" {
            assemble_options.write_listing_output_with_format(std::io::stdout(), listing_format);
        }
        else {
            let file = File::create(dest).map_err(|e| {
                BasmError::Io {
                    io: e,
                    ctx: format!("creating {dest}")
                }
            })?;
            assemble_options.write_listing_output_with_format(file, listing_format);
        }
    }

    // *After* the listing, never before: installing a listing writer replaces
    // the whole output builder, collector and all, so asking for the map first
    // loses it. Asking second means both are wanted and both come out - the
    // text through the real writer, the map alongside it.
    let lines_in_snapshot =
        matches.get_flag("SNAPSHOT") && assemble_options.get_flag(AssemblingOptionFlags::SnaSrcl);
    if (matches.get_one::<String>("SOURCE_MAP_OUTPUT").is_some() || lines_in_snapshot) && !dry_run {
        assemble_options.record_source_map();
    }

    let options = EnvOptions::new(parse_options, assemble_options, o);

    let (_tokens, mut env) =
        visit_tokens_all_passes_with_options(listing, options).map_err(|(_t_, mut env, e)| {
            let _ = env.handle_print(); // do the prints even if there is an assembling issue
            BasmError::AssemblerError {
                error: Box::new(AssemblerError::AlreadyRenderedError(e.to_string()))
            }
        })?;

    let _ = env
        .handle_post_actions(listing)
        .map(|(remu, wabp)| -> Result<(), BasmError> {
            if dry_run {
                return Ok(());
            }

            if let Some(remu) = remu
                && let Some(fname) = matches.get_one::<String>("REMU_OUTPUT")
            {
                let content = remu.data();
                fs_err::write(fname, content).map_err(|e| {
                    BasmError::Io {
                        io: e,
                        ctx: format!("Error while saving {fname}")
                    }
                })?;
            }

            if let Some(wabp) = wabp
                && let Some(fname) = matches.get_one::<String>("WABP_OUTPUT")
            {
                let content = wabp.data();
                fs_err::write(fname, content).map_err(|e| {
                    BasmError::Io {
                        io: e,
                        ctx: format!("Error while saving {fname}")
                    }
                })?;
            }

            Ok(())
        })
        .map_err(|e| {
            BasmError::AssemblerError {
                error: Box::new(AssemblerError::AlreadyRenderedError(e.to_string()))
            }
        })?;

    if let Some(dest) = matches.get_one::<String>("SYMBOLS_OUTPUT")
        && !dry_run
    {
        let kind = matches.get_one::<String>("SYMBOLS_KIND").unwrap();
        let kind = SymbolOutputFormat::from_str(kind).unwrap();
        if dest == "-" {
            env.generate_symbols_output(&mut std::io::stdout(), kind)
        }
        else {
            let mut f = File::create(dest).map_err(|e| {
                BasmError::Io {
                    io: e,
                    ctx: format!("creating {dest}")
                }
            })?;
            env.generate_symbols_output(&mut f, kind)
        }
        .map_err(|err| {
            BasmError::ListingGeneration {
                msg: err.to_string()
            }
        })?;
    }

    if let Some(dest) = matches.get_one::<String>("SOURCE_MAP_OUTPUT")
        && !dry_run
    {
        save_source_map(dest, &env, matches)?;
    }

    if lines_in_snapshot && !dry_run {
        env.add_source_lines_to_snapshot();
    }

    Ok(env)
}

/// Write the source map and the symbol table, as JSON.
///
/// The point of the file is to be read *instead of* assembling: a debug
/// session that has this does not need to build the same program a second time
/// to learn where its lines went.
fn save_source_map(dest: &str, env: &Env, matches: &ArgMatches) -> Result<(), BasmError> {
    use cpclib_asm::assembler::listing_output::SourceMapFile;

    let Some(map) = env.source_map()
    else {
        return Err(BasmError::ListingGeneration {
            msg: "no source map was collected".to_owned()
        });
    };

    // `integer()` answers for an address as well as for an `equ`, which is what
    // a debugger wants in a watch expression - but only a label is a *place*,
    // so which is which is recorded alongside.
    let mut symbols = std::collections::HashMap::new();
    let mut address_symbols = std::collections::BTreeSet::new();
    for (name, value) in env.symbols().expression_symbol().iter() {
        let Some(address) = value.integer().and_then(|v| u32::try_from(v).ok())
        else {
            continue;
        };
        let name = name.value().to_string();
        if value.address().is_some() {
            address_symbols.insert(name.clone());
        }
        symbols.insert(name, address);
    }

    // Recorded verbatim: the same source tree with different `-D` values is a
    // different program, and nothing else in the file would show it.
    let definitions = SourceMapFile::definitions_from_arguments(
        matches
            .get_many::<String>("DEFINE_SYMBOL")
            .into_iter()
            .flatten()
    );

    // Everything a debugger would otherwise assemble this program to learn:
    // its own `BREAKPOINT` directives (no emulator adopts the ones a `.sna`
    // carries), the assembled bytes (for telling two pages apart by what is
    // really in memory), and where it starts.
    let entry_point = match env.sna().get_value(&cpclib_sna::SnapshotFlag::Z80_PC) {
        cpclib_sna::FlagValue::Word(pc) => Some(pc),
        cpclib_sna::FlagValue::Byte(pc) => Some(pc as u16),
        _ => None
    };
    let file = SourceMapFile::new(map, symbols, definitions)
        .with_address_symbols(address_symbols)
        .with_program(
            env.assembled_breakpoints(),
            // This snapshot was built by the assembler itself, never loaded
            // from an external file, so the RLE-corruption path memory_dump()
            // can fail on is unreachable here.
            &env.sna()
                .memory_dump()
                .expect("assembler-built snapshot memory is always well-formed"),
            entry_point
        );

    let text = serde_json::to_string(&file).map_err(|e| {
        BasmError::ListingGeneration {
            msg: format!("could not encode the source map: {e}")
        }
    })?;
    fs_err::write(dest, text).map_err(|e| {
        BasmError::Io {
            io: e,
            ctx: format!("creating {dest}")
        }
    })?;
    Ok(())
}

/// Helper function to save binary data to a file
fn save_binary_to_file(
    pc_filename: &str,
    binary: &[u8],
    matches: &ArgMatches,
    env: &Env
) -> Result<(), BasmError> {
    if pc_filename.to_lowercase().ends_with(".sna") && !matches.get_flag("SNAPSHOT") {
        env.observer().emit_stderr(
            "[WARNING] You are saving a file with .sna extension without using --sna flag"
        );
    }

    let any_fname: AnyFileNameOwned = AnyFileNameOwned::from(pc_filename);
    let any_fname = any_fname.as_any_filename();
    let amsdos_filename = AmsdosFileName::try_from(any_fname.content_filename());

    // Raise an error if the filename is not compatible with the header
    if (matches.get_flag("BINARY_HEADER") || matches.get_flag("BASIC_HEADER"))
        && amsdos_filename.is_err()
    {
        return Err(BasmError::InvalidAmsdosFilename {
            filename: pc_filename.to_string()
        });
    }

    // Compute the headers if needed
    let header = if matches.get_flag("BINARY_HEADER") || any_fname.use_image() {
        AmsdosHeader::compute_binary_header(
            &amsdos_filename.unwrap(),
            env.loading_address().unwrap(),
            env.execution_address().unwrap(),
            binary
        )
        .as_bytes()
        .to_vec()
    }
    else if matches.get_flag("BASIC_HEADER") {
        AmsdosHeader::compute_basic_header(&amsdos_filename.unwrap(), binary)
            .as_bytes()
            .to_vec()
    }
    else {
        Vec::new()
    };

    if any_fname.use_image() {
        // BUG here we are not able to handle ASCII files. will do it only if needed
        let disc_filename = any_fname.image_filename().unwrap();
        let mut disc = open_disc(disc_filename, false)
            .map_err(|msg| AssemblerError::AlreadyRenderedError(format!("Disc error: {msg}")))?;

        let head = Head::A;
        let system = false;
        let read_only = false;

        let amsdos_file =
            AmsdosFile::from_header_and_buffer(AmsdosHeader::from_buffer(&header), binary)?;
        disc.add_amsdos_file(
            &amsdos_file,
            head,
            read_only,
            system,
            env.options().assemble_options().save_behavior()
        )?;

        disc.save(disc_filename).map_err(|e| {
            AssemblerError::AssemblingError {
                msg: format!("Error while saving {e}")
            }
        })?;
    }
    else {
        // Save file on disc
        let mut f = File::create(pc_filename).map_err(|e| {
            BasmError::Io {
                io: e,
                ctx: format!("creating \"{pc_filename}\"")
            }
        })?;
        if !header.is_empty() {
            f.write_all(&header).map_err(|e| {
                BasmError::Io {
                    io: e,
                    ctx: format!("saving \"{pc_filename}\"")
                }
            })?;
        }
        f.write_all(binary).map_err(|e| {
            BasmError::Io {
                io: e,
                ctx: format!("saving \"{pc_filename}\"")
            }
        })?;
    }

    Ok(())
}

/// Save the provided result
/// TODO manage the various save options and delegate them with save commands
pub fn save(matches: &ArgMatches, env: &Env) -> Result<(), BasmError> {
    let show_progress = matches.get_flag("PROGRESS");
    // `env.save_cpr`/`env.save_sna` already no-op under dry_run (the flag
    // travels with `env`'s own options, set in `assemble()`) — this local
    // copy is only needed to gate what `save()` does *outside* `Env`:
    // `save_binary_to_file`'s raw file/disc writes, and (real hardware!)
    // uploading to a physical M4 over `xferlib`.
    let dry_run = matches.get_flag("DRY_RUN");

    if matches.get_flag("SNAPSHOT")
        && !matches.contains_id("TO_M4")
        && !matches.contains_id("OUTPUT")
    {
        return Err(BasmError::InvalidArgument(
            "You have not provided an output file name for the snapshot".to_owned()
        ));
    }

    if matches.get_flag("CPR") {
        let pc_filename = matches.get_one::<String>("OUTPUT").unwrap();
        env.save_cpr(pc_filename.clone())?;
    }
    else if matches.get_flag("SNAPSHOT") && matches.contains_id("OUTPUT") {
        // Get the appropriate filename
        let pc_filename = matches.get_one::<String>("OUTPUT").unwrap();

        env.save_sna(pc_filename.clone()).map_err(|e| {
            BasmError::Io {
                io: e,
                ctx: format!("saving \"{pc_filename}\"")
            }
        })?;

        #[cfg(feature = "xferlib")]
        if let Some(m4) = matches.get_one::<String>("TO_M4")
            && !dry_run
        {
            #[cfg(feature = "indicatif")]
            let bar = if show_progress {
                Some(Progress::instance().add_bar("Send to M4"))
            }
            else {
                None
            };

            let xfer = CpcXfer::new(m4);
            xfer.upload_and_run(pc_filename, None)
                .expect("An error occured while transfering the snapshot");

            #[cfg(feature = "indicatif")]
            if let Some(bar) = bar {
                Progress::instance().remove_bar_ok(&bar);
            }
        }
    }
    else if cfg!(feature = "xferlib")
        && matches.contains_id("TO_M4")
        && !matches.contains_id("OUTPUT")
        && !dry_run
    {
        #[cfg(feature = "xferlib")]
        {
            let sna = env.sna();
            let m4 = matches.get_one::<String>("TO_M4").unwrap();

            #[cfg(feature = "indicatif")]
            let bar = if show_progress {
                Some(Progress::instance().add_bar("Send to M4"))
            }
            else {
                None
            };

            let xfer = CpcXfer::new(m4);
            xfer.upload_and_run_sna(sna)
                .expect("An error occured while transfering the snapshot");

            #[cfg(feature = "indicatif")]
            if let Some(bar) = bar {
                Progress::instance().remove_bar_ok(&bar);
            }
        }
    }
    else if matches.contains_id("OUTPUT")
        || matches.get_flag("DB_LIST")
        || env.output_filename().is_some()
    {
        // Collect the produced bytes
        let binary = env.produced_bytes();

        if matches.get_flag("DB_LIST") {
            let bytes = env.produced_bytes();
            if !bytes.is_empty() {
                let listing = Listing::from(bytes.as_ref());
                env.observer().emit_stdout(&format!(
                    "{}",
                    PrintableListing::from(&Listing::from(listing))
                ));
            }
        }
        else if dry_run {
            // Nothing to write.
        }
        else {
            // Collect filenames from both command-line and OUTPUT directive
            let cmd_filename = matches.get_one::<String>("OUTPUT").map(|s| s.as_str());
            let directive_filename = env.output_filename();

            // Save to OUTPUT directive filename if present
            if let Some(directive_fname) = directive_filename {
                save_binary_to_file(directive_fname, &binary, matches, env)?;
            }

            // Save to command-line filename if present and different from directive
            if let Some(cmd_fname) = cmd_filename {
                // Only save if it's different from the directive filename (avoid saving twice to same file)
                if directive_filename != Some(cmd_fname) {
                    save_binary_to_file(cmd_fname, &binary, matches, env)?;
                }
            }
        }
    }

    Ok(())
}

/// Launch the assembling of everythin
pub fn process(
    matches: &ArgMatches,
    o: Arc<dyn EnvEventObserver>
) -> Result<(Env, Vec<Box<AssemblerError>>), BasmError> {
    // Handle the display of embedded files list
    if matches.get_flag("LIST_EMBEDDED") {
        use crate::embedded::EmbeddedFiles;
        for fname in EmbeddedFiles::iter() {
            o.emit_stdout(&format!("{fname}"))
        }
        std::process::exit(0);
    }

    // Handle the display of a specific embedded file
    if let Some(fname) = matches.get_one::<String>("VIEW_EMBEDDED") {
        use crate::embedded::EmbeddedFiles;

        match EmbeddedFiles::get(fname) {
            Some(content) => {
                o.emit_stdout(std::str::from_utf8(content.data.as_ref()).unwrap());
                std::process::exit(0);
            },
            None => {
                o.emit_stderr(&format!("Embedded file {fname} does not exist"));
                std::process::exit(-1);
            }
        }
    }

    // standard assembling
    let (listing, options) = parse(matches)?;
    // Any `PRINT_PARSE` the source hit is buffered, not printed live (see
    // `ParserOptions::print_parse_buffer`'s own doc) - flush it through this
    // caller's own observer now that parsing has actually finished.
    for line in options.print_parse_buffer.lock().unwrap().drain(..) {
        o.emit_stdout(&format!("{line}\n"));
    }
    let env = assemble(matches, &listing, options, o.clone()).map_err(move |error| {
        BasmError::ErrorWithListing {
            error: Box::new(error),
            listing: Box::new(listing)
        }
    })?;

    //  o.emit_stderr(format!("TODO: include parse warnings");
    // warnings.extend_from_slice(env.warnings());
    let warnings: Vec<Box<AssemblerError>> = env.warnings().iter().cloned().map(Box::new).collect();

    if matches.get_flag("WERROR") && !warnings.is_empty() {
        const KEPT: usize = 10;

        if warnings.len() > KEPT {
            o.emit_stderr("Warnings are considered to be errors. The first 10 have been kept.");
        }
        else {
            o.deref()
                .emit_stderr("Warnings are considered to be errors.");
        }

        // keep only the first 10
        Err(AssemblerError::MultipleErrors {
            errors: warnings.into_iter().take(KEPT).collect_vec()
        }
        .into())
    }
    else {
        save(matches, &env)?;
        Ok((env, warnings))
    }
}

static EMBEDDED_FILES_NAME: LazyLock<Vec<String>> =
    LazyLock::new(|| EmbeddedFiles::iter().map(|s| s.into_owned()).collect_vec());
static EMBEDDED_FILES: LazyLock<Vec<PossibleValue>> = LazyLock::new(|| {
    EMBEDDED_FILES_NAME
        .iter()
        .map(|s| PossibleValue::from(s.as_str()))
        .collect_vec()
});

fn listing_format_from_matches(matches: &ArgMatches) -> Result<ListingOutputFormat, BasmError> {
    let mut format = ListingOutputFormat::default();

    if let Some(template) = matches.get_one::<String>("LISTING_LINE_TEMPLATE") {
        format.listing_line_template = template.to_string();
    }

    if let Some(radix) = matches.get_one::<String>("LISTING_ADDRESS_RADIX") {
        format.address_radix = match radix.as_str() {
            "hex" => ListingAddressRadix::Hex,
            "dec" => ListingAddressRadix::Dec,
            value => {
                return Err(BasmError::InvalidArgument(format!(
                    "Invalid listing address radix {value}. Expected hex or dec"
                )));
            }
        };
    }

    if let Some(bytes_per_line) = matches.get_one::<usize>("LISTING_BYTES_PER_LINE") {
        format.bytes_per_line = *bytes_per_line;
    }

    if matches.get_flag("LISTING_NO_LINE_NUMBERS") {
        format.show_line_numbers = false;
    }

    if matches.get_flag("LISTING_NO_PHYSICAL_ADDRESS") {
        format.show_physical_address = false;
    }

    if let Some(source_mode) = matches.get_one::<String>("LISTING_SOURCE_MODE") {
        format.source_file_output_mode = match source_mode.as_str() {
            "none" => ListingSourceFileOutputMode::None,
            "header" => ListingSourceFileOutputMode::Header,
            "filemap" => ListingSourceFileOutputMode::FileMap,
            value => {
                return Err(BasmError::InvalidArgument(format!(
                    "Invalid listing source mode {value}. Expected none, header or filemap"
                )));
            }
        };
    }

    Ok(format)
}

fn listing_output_uses_html(dest: &str) -> bool {
    dest.to_ascii_lowercase().ends_with(".html")
}

/// Generated the clap Commands
pub fn build_args_parser() -> clap::Command {
    let cmd = Command::new("basm")
					.author("Krusty/Benediction")
                    .version(built_info::PKG_VERSION)
					.about("Benediction ASM -- z80 assembler that mainly targets Amstrad CPC")
                    .after_help("Still a Work In Progress assembler")
                    .arg(
                        Arg::new("INLINE")
                            .help("Z80 code is provided inline")
                            .long("inline")
                    )
                    .arg(
						Arg::new("INPUT")
							.help("Input file to read.")
                            .value_hint(ValueHint::FilePath)
                            .action(ArgAction::Set)
                    )

					.arg(
                        Arg::new("DB_LIST")
                        .help("Write a db list on screen (usefull to get the value of an opcode)")
                        .long("db")
                        .action(ArgAction::SetTrue)
                    )
                    .arg(Arg::new("LISTING_OUTPUT")
                        .help("Filename of the listing output.")
                        .long("lst")
                        .value_hint(ValueHint::FilePath)
                    )
                    .arg(Arg::new("SOURCE_MAP_OUTPUT")
                        .help("Filename of the source map output (JSON).")
                        .long_help("Filename of the source map output (JSON).\n\
\n\
Records which address every source line was assembled to, with its columns and \
page, plus the symbol table. A debugger given this file does not have to \
assemble the program again to know where its lines went.")
                        .long("sourcemap")
                        .value_hint(ValueHint::FilePath)
                    )
                    .arg(Arg::new("LISTING_LINE_TEMPLATE")
                        .help("Template used to render listing lines")
                        .long_help("Template used to render listing lines. When omitted, the default template is:\n\
{A} {P} {C} {L4} {S} | {SR}\n\
\n\
Supported placeholders:\n\
{A}: Instruction address (formatted with --lst-address-radix and width settings).\n\
{P}: Physical address column (empty when --lst-no-physical-address is used).\n\
{C}: Emitted opcodes for the current rendered chunk, as hex bytes separated by spaces.\n\
{CX}: Like {C}, padded with spaces up to --lst-bytes-per-line width (8 by default).\n\
{F}: Zero-based source file index (root source file is 0, then include order).\n\
{F2}: Like {F}, right-aligned on width 2.\n\
{F3}: Like {F}, right-aligned on width 3.\n\
{L}: Source line number (starting at 1). Empty when --lst-no-line-numbers is used.\n\
{L3}: Like {L}, right-aligned on width 3.\n\
{L4}: Like {L}, right-aligned on width 4.\n\
{L5}: Like {L}, right-aligned on width 5.\n\
{S}: Source code text for the emitted line after listing-time pattern expansion (for example {{line}} -> 0), trimmed on the left and capped to 80 characters.\n\
{SR}: Raw source code text for the emitted line (before expansion), trimmed on the left and capped to 80 characters.\n\
\n\
If a placeholder appears multiple times in the template, only the first occurrence is rendered and subsequent occurrences are ignored.")
                        .long("lst-template")
                        .default_value(DEFAULT_LISTING_LINE_TEMPLATE)
                        .requires("LISTING_OUTPUT")
                    )
                    .arg(Arg::new("LISTING_SOURCE_MODE")
                        .help("How source file names are rendered in listing output")
                        .long("lst-source-mode")
                        .value_parser(["none", "header", "filemap"])
                        .default_value("header")
                        .requires("LISTING_OUTPUT")
                    )
                    .arg(Arg::new("LISTING_ADDRESS_RADIX")
                        .help("Radix used to format listing addresses")
                        .long("lst-address-radix")
                        .value_parser(["hex", "dec"])
                        .default_value("hex")
                        .requires("LISTING_OUTPUT")
                    )
                    .arg(Arg::new("LISTING_BYTES_PER_LINE")
                        .help("Number of machine-code bytes emitted per listing line")
                        .long("lst-bytes-per-line")
                        .value_parser(clap::value_parser!(usize))
                        .requires("LISTING_OUTPUT")
                    )
                    .arg(Arg::new("LISTING_NO_LINE_NUMBERS")
                        .help("Hide source line numbers in listing output")
                        .long("lst-no-line-numbers")
                        .action(ArgAction::SetTrue)
                        .requires("LISTING_OUTPUT")
                    )
                    .arg(Arg::new("LISTING_NO_PHYSICAL_ADDRESS")
                        .help("Hide physical address column in listing output")
                        .long("lst-no-physical-address")
                        .action(ArgAction::SetTrue)
                        .requires("LISTING_OUTPUT")
                    )
                    .arg(Arg::new("REMU_OUTPUT")
                        .help("Filename to store the remu file used by Ace to import label and debug information")
                        .long("remu")
                        .alias("ace")
                        .value_hint(ValueHint::FilePath)
                    )
                    .arg(Arg::new("WABP_OUTPUT")
                            .help("Filename to stare the WABP file use to provide Winape breakpoints")
                            .long("wabp")
                            .value_hint(ValueHint::FilePath)
                    )
                    .arg(Arg::new("BREAKPOINT_AS_OPCODES")
                        .help("Breakpoints are stored as opcodes (mainly interesting for winape emulation)")
                        .long("breakpoint-as-opcode")
                        .action(ArgAction::SetTrue)
                    )
                    .arg(Arg::new("NO_BRK_LABELS")
                        .help("Labels named BRK... (or @BRK..., or a local .BRK...) are not breakpoints (by default they are, as in rasm)")
                        .long("no-brk-labels")
                        .action(ArgAction::SetTrue)
                    )
                    .arg(Arg::new("SYMBOLS_OUTPUT")
                        .help("Filename of the output symbols file.")
                        .long("sym")                      
                        .value_hint(ValueHint::FilePath)
                    )
                    .arg(Arg::new("SYMBOLS_KIND")                        
                        .help("Format of the output symbols file")
                        .long("sym_kind")
                        .value_parser(["winape", "basm"])
                        .default_value("basm")
                    )
					.arg(
						Arg::new("OUTPUT")
							.help("Filename of the output.")
							.short('o')
                            .num_args(1)
							.long("output")
                            .value_hint(ValueHint::FilePath)
                            .allow_hyphen_values(true)
					)
                    .group(
                        ArgGroup::new("ANY_OUTPUT")
                            .args(["DB_LIST", "OUTPUT"])
                            .required(false)
                    )
					.arg(
						Arg::new("BASIC_HEADER")
							.help("Request a Basic header (the very first instruction has to be the LOCOMOTIVE directive).")
							.long("basic")
							.alias("basicheader")
                            .action(ArgAction::SetTrue)
					)
					.arg(
						Arg::new("BINARY_HEADER")
							.help("Request a binary header")
							.long("binary")
							.alias("header")
							.alias("binaryheader")
                            .action(ArgAction::SetTrue)
                    )
                    .arg(
                        Arg::new("CPR")
                         .help("Generate a CPR")
                         .long("cartridge")
                         .alias("cpr")
                         .action(ArgAction::SetTrue)
                         .requires("OUTPUT")
                    )
                    .arg(
                        Arg::new("SNAPSHOT")
                            .help("Generate a snapshot")
                            .long("snapshot")
                            .alias("sna")
                            .action(ArgAction::SetTrue)
                            .conflicts_with("CPR")
                    )
                    .arg(
                        Arg::new("NO_SNA_CHUNK")
                            .help("Deactivate some snapshot chunks (comma separated)")
                            .long("nochunk")
                            .value_delimiter(',')
                            .value_names(["CODE"])
                            .value_parser(["BRKC", "BRKS", "REMU", "SRCL", "SYMB"])
                    )
					.arg(
						Arg::new("CASE_INSENSITIVE")
							.help("Configure the assembler to be case insensitive.")
							.long("case-insensitive")
							.short('i')
                            .action(ArgAction::SetTrue)
					)
                    .arg(
                        Arg::new("DISABLE_WARNINGS")
                            .help("Do not generate warnings")
                            .long("disable-warnings")
                            .alias("no-warnings")
                            .action(ArgAction::SetTrue)
                    )
                    .arg(
                        Arg::new("DISABLE_WARNING_CATEGORY")
                            .help("Disable one specific class of warning, without disabling the others (repeatable)")
                            .long("disable-warning")
                            .action(ArgAction::Append)
                            .number_of_values(1)
                            .value_parser([
                                "fake-instruction",
                                "redundant-accumulator-prefix",
                                "override-memory",
                                "overflow",
                                "real-value-truncated"
                            ])
                    )
                    .arg(
                        Arg::new("DOTTED_DIRECTIVES")
                            .help("Expect directives to by prefixed with a dot")
                            .long("directives-prefixed-by-dot")
                            .short('d')
                            .action(ArgAction::SetTrue)
                    )
                    .arg(
                        Arg::new("INCLUDE_DIRECTORIES")
                            .help("Provide additional directories used to search files")
                            .long("include")
                            .short('I')
                            .action(ArgAction::Append)
                            .number_of_values(1)
                            .value_hint(ValueHint::DirPath)
                    )
                    .arg(
                        Arg::new("DEFINE_SYMBOL")
                            .help("Provide a symbol with its value (default set to 1)")
                            .long("define")
                            .short('D')
                            .action(ArgAction::Append)
                            .number_of_values(1)
                    )
                    .arg(
                        Arg::new("NO_FORCED_VOID")
                        .help("By default (void) is mandatory on macro without parameters. This option disable this behavior")
                        .long("no-forced-void")
                        .action(ArgAction::SetTrue)
                    )
                    .arg(
                        Arg::new("DEBUG")
                        .help("Trace more information to help debug")
                        .long("debug")
                        .action(ArgAction::SetTrue)
                    )
                    .arg(
                        Arg::new("DRY_RUN")
                        .help("Assemble normally but write nothing to disk (no output/listing/symbols file, no BUILDSNA/BUILDCPR, no SAVE/WRITE) and never upload to a real M4. Useful to check a file compiles without producing/touching any output.")
                        .long("dry-run")
                        .action(ArgAction::SetTrue)
                    )
                    .arg(
                        Arg::new("FORBID_MEMORY_OVERRIDE")
                        .help("Forbid memory override (convert warnings to errors)")
                        .long("forbid-memory-override")
                        .alias("no-override")
                        .action(ArgAction::SetTrue)
                    )
                    .arg(
                        Arg::new("OVERRIDE")
                        .help("Override file when already stored in a disc")
                        .long("override")
                        .action(ArgAction::SetTrue)
                    )
                    .arg(
                        Arg::new("BACKUP")
                            .help("Backup an existing file when saved on disc")
                            .long("backup")
                            .conflicts_with("OVERRIDE")
                            .action(ArgAction::SetTrue)
                    )
                    .arg(
                        Arg::new("DOUBLE_SIDED_DISC")
                            .help("A disc built by SAVE is double sided (two AMSDOS sides, each with its own catalog; the last argument of SAVE selects the side: 0 or 1). Without this option, the disc is double sided only when the first file saved goes to its side 1")
                            .long("double-sided-disc")
                            .action(ArgAction::SetTrue)
                    )
                    .arg(
                        Arg::new("ORGAMS")
                        .help("Main source is at ORGAMS format")
                        .long("orgams")
                        .action(ArgAction::SetTrue)
                    )
                    ;

    let cmd = if cfg!(feature = "xferlib") {
        cmd.arg(
            Arg::new("TO_M4")
                .help("Provide the IP address of the M4")
                .long("m4")
        )
    }
    else {
        cmd
    };

    cmd.arg(
        Arg::new("LOAD_SYMBOLS")
            .help("Load symbols from the given file")
            .short('l')
            .action(ArgAction::Append)
            .number_of_values(1)
    )
    .arg(
        Arg::new("WERROR")
            .help("Warning are considered to be errors")
            .long("Werror")
            .action(ArgAction::SetTrue)
    )
    .arg(
        Arg::new("PROGRESS")
            .help("Show a progress bar.")
            .long("progress")
            .action(ArgAction::SetTrue)
    )
    .arg(
        Arg::new("LIST_EMBEDDED")
            .help("List the embedded files")
            .long("list-embedded")
            .action(ArgAction::SetTrue)
    )
    .arg(
        Arg::new("VIEW_EMBEDDED")
            .help("Display one specific embedded file")
            .long("view-embedded")
            .number_of_values(1)
            .value_parser(PossibleValuesParser::new(EMBEDDED_FILES.iter().cloned()))
    )
    .group(
        // only one type of header can be provided
        ArgGroup::new("HEADER").args(["BINARY_HEADER", "BASIC_HEADER"])
    )
    .group(
        // only one type of output can be provided
        ArgGroup::new("ARTEFACT_TYPE").args(["BINARY_HEADER", "BASIC_HEADER", "SNAPSHOT", "CPR"])
    )
    .group(
        ArgGroup::new("ANY_INPUT")
            .args(["INLINE", "INPUT", "LIST_EMBEDDED", "VIEW_EMBEDDED"])
            //  .required(true)
          //  .conflicts_with("version")
    )
}

#[cfg(test)]
mod tests {
    use super::listing_output_uses_html;

    #[test]
    fn html_listing_destination_is_detected_case_insensitively() {
        assert!(listing_output_uses_html("demo.HTML"));
        assert!(listing_output_uses_html("demo.listing.html"));
    }

    #[test]
    fn non_html_listing_destination_keeps_text_renderer() {
        assert!(!listing_output_uses_html("demo.lst"));
        assert!(!listing_output_uses_html("-"));
    }

    /// `PRINT_PARSE` (`ASMCONTROL PRINT_PARSE, "..."`) is buffered at parse
    /// time (see `cpclib_asm::parser::context::ParserOptions::
    /// print_parse_buffer`'s own doc), and `process` - the exact function
    /// bndbuild's *embedded* (in-process) `basm` task calls, reached in turn
    /// from a real build run inside the LSP/DAP servers - drains and
    /// redelivers it through whichever `EventObserver` it was given, right
    /// after `parse` returns. This is the full round trip proving both
    /// halves of that contract:
    ///
    /// - the standalone `basm` binary's own `main()` passes `Arc::new(())`
    ///   (whose `emit_stdout` really does `println!`) - the message must
    ///   still reach real stdout for that caller, just after parsing
    ///   finishes rather than live-interleaved with it.
    /// - bndbuild's embedded task passes a real, non-printing observer
    ///   (`StreamingObserver`/`CapturingObserver`-shaped) - the message must
    ///   reach *that* observer and never touch the real process stdout,
    ///   which is what corrupted the LSP's JSON-RPC transport before this
    ///   was fixed.
    ///
    /// `#[ignore]`d for the same reason `cpclib-asm`'s own former
    /// stdout-capture test was: `gag::BufferRedirect::stdout()` grabs the
    /// real process fd, which any concurrently-running test (including
    /// cargo's own "test ... ok" lines) would leak into. Run alone:
    /// `cargo test -p cpclib-basm --lib -- --ignored --test-threads=1
    /// --nocapture print_parse_never_touches_the_real_stdout`.
    #[test]
    #[ignore = "captures the real process stdout fd; must run alone, see doc comment"]
    fn print_parse_never_touches_the_real_stdout_but_still_reaches_the_observer() {
        use std::sync::Arc;

        use cpclib_common::event::CapturingObserver;

        let dir = camino_tempfile::tempdir().unwrap();
        let entry = dir.path().join("main.asm");
        std::fs::write(
            &entry,
            "    ASMCONTROL PRINT_PARSE, \"hello from parse time\"\n    org 0x4000\n    ret\n"
        )
        .unwrap();
        let matches = crate::build_args_parser()
            .try_get_matches_from(["basm", entry.as_str()])
            .unwrap();

        // The standalone-CLI shape: message still reaches real stdout,
        // just after parsing (not interleaved with it) - the pre-existing
        // guarantee, delivered through the new, safe mechanism.
        {
            let stdout = gag::BufferRedirect::stdout().unwrap();
            let o: Arc<dyn cpclib_asm::EnvEventObserver> = Arc::new(());
            crate::process(&matches, o).unwrap();
            let mut buf = String::new();
            std::io::Read::read_to_string(&mut stdout.into_inner(), &mut buf).unwrap();
            assert!(
                buf.contains("[PARSE]") && buf.contains("hello from parse time"),
                "expected PRINT_PARSE to still reach real stdout for the () \
                 observer (standalone-CLI shape), got: {buf:?}"
            );
        }

        // The embedded-task shape: nothing reaches real stdout, but the
        // message does reach the caller's own observer.
        {
            let stdout = gag::BufferRedirect::stdout().unwrap();
            let captured = Arc::new(CapturingObserver::new());
            crate::process(&matches, captured.clone()).unwrap();
            let mut buf = String::new();
            std::io::Read::read_to_string(&mut stdout.into_inner(), &mut buf).unwrap();
            assert!(
                buf.is_empty(),
                "PRINT_PARSE must never touch the real process stdout when \
                 the caller supplied a non-printing observer - this is \
                 exactly what corrupted the LSP's JSON-RPC transport before \
                 this was fixed. Leaked: {buf:?}"
            );
            assert!(
                captured.stdout_joined().contains("hello from parse time"),
                "the message must still reach the caller's own observer, \
                 got: {:?}",
                captured.stdout_joined()
            );
        }
    }
}
