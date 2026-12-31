use std::fmt::Display;
use std::io;
use std::io::Write;
use std::ops::Deref;
use std::sync::Arc;

use cpclib_amsdos::{AmsdosDisc as _, AmsdosError, AmsdosFile, AmsdosFileName, AmsdosHeader};
use cpclib_asm::AssemblingOptionFlags;
use cpclib_asm::assembler::file::get_filename_to_read;
use cpclib_asm::assembler::listing_output::ListingOutputKind;
use cpclib_asm::preamble::file::read_source;
use cpclib_asm::preamble::symbols_output::SymbolOutputFormat;
use cpclib_asm::preamble::*;
use cpclib_asm::progress::{Progress, normalize};
use cpclib_common::camino::Utf8Path;
use cpclib_common::itertools::Itertools;
use cpclib_common::winnow::Parser;
use cpclib_common::winnow::combinator::alt;
use cpclib_disc::disc::Disc;
use cpclib_disc::edsk::Head;
use cpclib_disc::open_disc;
#[cfg(feature = "xferlib")]
use cpclib_xfer::CpcXfer;
use file::AnyFileNameOwned;
use fs_err::File;

pub mod cmdline;

pub use cmdline::{BasmArgs, build_args_parser};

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

/// Parse the given code.
/// TODO read options to configure the search path
pub fn parse(args: &BasmArgs) -> Result<(LocatedListing, ParserOptions), BasmError> {
    let inline_fname = "<inline code>";
    let filename = args.input.as_deref().unwrap_or(inline_fname);

    let show_progress = args.progress;

    // prepare the context for the included directories
    let mut options = ParserOptions::default();
    options.set_dotted_directives(args.dotted_directives);
    options.show_progress = show_progress;
    options.set_disabled_warning_categories(args.disabled_warning_categories());

    if args.orgams {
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
    for directory in &args.include_directories {
        if !Utf8Path::new(directory).is_dir() {
            return Err(BasmError::NotAValidDirectory {
                path: directory.to_owned()
            });
        }
        options.add_search_path(directory)?;
    }

    let mut builder = options.clone().context_builder();

    // get the source code if any
    let (builder, code) = if args.input.is_some() {
        builder = builder.set_current_filename(filename);
        let fname = get_filename_to_read(filename, &options, None)?;

        let src = read_source(fname, &options)?;
        (builder, src)
    }
    else if let Some(code) = &args.inline {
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
    args: &BasmArgs,
    listing: &LocatedListing,
    parse_options: ParserOptions,
    o: Arc<dyn EnvEventObserver>
) -> Result<Env, BasmError> {
    let _show_progress = args.progress;

    let mut assemble_options = AssemblingOptions::default();

    assemble_options.set_case_sensitive(!args.case_insensitive);
    if args.disable_warnings {
        assemble_options.disable_warnings();
    }
    for category in args.disabled_warning_categories().iter() {
        assemble_options.disable_warning_category(category);
    }

    assemble_options.set_force_void(!args.no_forced_void);
    assemble_options.set_debug(args.debug);
    assemble_options.set_forbid_memory_override(args.forbid_memory_override);
    let dry_run = args.dry_run;
    assemble_options.set_dry_run(dry_run);

    assemble_options.set_double_sided_disc(args.double_sided_disc);

    if args.override_file {
        assemble_options
            .set_save_behavior(cpclib_amsdos::AmsdosAddBehavior::ReplaceAndEraseIfPresent);
    }
    else if args.backup {
        assemble_options.set_save_behavior(cpclib_amsdos::AmsdosAddBehavior::BackupIfPresent);
    }
    else {
        assemble_options.set_save_behavior(cpclib_amsdos::AmsdosAddBehavior::FailIfPresent);
    }

    for chunk in &args.no_sna_chunks {
        let flag = AssemblingOptionFlags::from_chunk(chunk).unwrap();
        assemble_options.set_flag(flag, false);
    }

    assemble_options.set_flag(
        AssemblingOptionFlags::RemuInFile,
        args.remu_output.is_some()
    );
    assemble_options.set_flag(
        AssemblingOptionFlags::WabpInFile,
        args.wabp_output.is_some()
    );
    assemble_options.set_flag(
        AssemblingOptionFlags::BreakpointAsOpcode,
        args.breakpoint_as_opcodes
    );
    assemble_options.set_flag(AssemblingOptionFlags::BrkLabels, !args.no_brk_labels);

    // TODO add symbols if any
    for path in &args.load_symbols {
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

    // Get the variables definition
    for definition in &args.defined_symbols {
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

    if let Some(dest) = &args.listing_output
        && !dry_run
    {
        let mut listing_format = args.listing_format();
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
        args.snapshot && assemble_options.get_flag(AssemblingOptionFlags::SnaSrcl);
    if (args.source_map_output.is_some() || lines_in_snapshot) && !dry_run {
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
                && let Some(fname) = &args.remu_output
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
                && let Some(fname) = &args.wabp_output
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

    if let Some(dest) = &args.symbols_output
        && !dry_run
    {
        let kind = SymbolOutputFormat::from(args.symbols_kind);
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

    if let Some(dest) = &args.source_map_output
        && !dry_run
    {
        save_source_map(dest, &env, args)?;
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
fn save_source_map(dest: &str, env: &Env, args: &BasmArgs) -> Result<(), BasmError> {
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
    let definitions = SourceMapFile::definitions_from_arguments(&args.defined_symbols);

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
    args: &BasmArgs,
    env: &Env
) -> Result<(), BasmError> {
    if pc_filename.to_lowercase().ends_with(".sna") && !args.snapshot {
        env.observer().emit_stderr(
            "[WARNING] You are saving a file with .sna extension without using --sna flag"
        );
    }

    let any_fname: AnyFileNameOwned = AnyFileNameOwned::from(pc_filename);
    let any_fname = any_fname.as_any_filename();
    let amsdos_filename = AmsdosFileName::try_from(any_fname.content_filename());

    // Raise an error if the filename is not compatible with the header
    if (args.binary_header || args.basic_header) && amsdos_filename.is_err() {
        return Err(BasmError::InvalidAmsdosFilename {
            filename: pc_filename.to_string()
        });
    }

    // Compute the headers if needed
    let header = if args.binary_header || any_fname.use_image() {
        AmsdosHeader::compute_binary_header(
            &amsdos_filename.unwrap(),
            env.loading_address().unwrap(),
            env.execution_address().unwrap(),
            binary
        )
        .as_bytes()
        .to_vec()
    }
    else if args.basic_header {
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
pub fn save(args: &BasmArgs, env: &Env) -> Result<(), BasmError> {
    let show_progress = args.progress;
    // `env.save_cpr`/`env.save_sna` already no-op under dry_run (the flag
    // travels with `env`'s own options, set in `assemble()`) — this local
    // copy is only needed to gate what `save()` does *outside* `Env`:
    // `save_binary_to_file`'s raw file/disc writes, and (real hardware!)
    // uploading to a physical M4 over `xferlib`.
    let dry_run = args.dry_run;

    if args.snapshot && args.m4().is_none() && args.output.is_none() {
        return Err(BasmError::InvalidArgument(
            "You have not provided an output file name for the snapshot".to_owned()
        ));
    }

    if args.cpr {
        let pc_filename = args
            .output
            .as_ref()
            .expect("clap wants an output for a cartridge");
        env.save_cpr(pc_filename.clone())?;
    }
    else if args.snapshot && args.output.is_some() {
        // Get the appropriate filename
        let pc_filename = args.output.as_ref().unwrap();

        env.save_sna(pc_filename.clone()).map_err(|e| {
            BasmError::Io {
                io: e,
                ctx: format!("saving \"{pc_filename}\"")
            }
        })?;

        #[cfg(feature = "xferlib")]
        if let Some(m4) = args.m4()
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
    else if cfg!(feature = "xferlib") && args.m4().is_some() && args.output.is_none() && !dry_run
    {
        #[cfg(feature = "xferlib")]
        {
            let sna = env.sna();
            let m4 = args.m4().unwrap();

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
    else if args.output.is_some() || args.db_list || env.output_filename().is_some() {
        // Collect the produced bytes
        let binary = env.produced_bytes();

        if args.db_list {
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
            let cmd_filename = args.output.as_deref();
            let directive_filename = env.output_filename();

            // Save to OUTPUT directive filename if present
            if let Some(directive_fname) = directive_filename {
                save_binary_to_file(directive_fname, &binary, args, env)?;
            }

            // Save to command-line filename if present and different from directive
            if let Some(cmd_fname) = cmd_filename {
                // Only save if it's different from the directive filename (avoid saving twice to same file)
                if directive_filename != Some(cmd_fname) {
                    save_binary_to_file(cmd_fname, &binary, args, env)?;
                }
            }
        }
    }

    Ok(())
}

/// Launch the assembling of everythin
pub fn process(
    args: &BasmArgs,
    o: Arc<dyn EnvEventObserver>
) -> Result<(Env, Vec<Box<AssemblerError>>), BasmError> {
    // Handle the display of embedded files list
    if args.list_embedded {
        use crate::embedded::EmbeddedFiles;
        for fname in EmbeddedFiles::iter() {
            o.emit_stdout(&format!("{fname}"))
        }
        std::process::exit(0);
    }

    // Handle the display of a specific embedded file
    if let Some(fname) = &args.view_embedded {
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
    let (listing, options) = parse(args)?;
    // Any `PRINT_PARSE` the source hit is buffered, not printed live (see
    // `ParserOptions::print_parse_buffer`'s own doc) - flush it through this
    // caller's own observer now that parsing has actually finished.
    for line in options.print_parse_buffer.lock().unwrap().drain(..) {
        o.emit_stdout(&format!("{line}\n"));
    }
    let env = assemble(args, &listing, options, o.clone()).map_err(move |error| {
        BasmError::ErrorWithListing {
            error: Box::new(error),
            listing: Box::new(listing)
        }
    })?;

    //  o.emit_stderr(format!("TODO: include parse warnings");
    // warnings.extend_from_slice(env.warnings());
    let warnings: Vec<Box<AssemblerError>> = env.warnings().iter().cloned().map(Box::new).collect();

    if args.werror && !warnings.is_empty() {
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
        save(args, &env)?;
        Ok((env, warnings))
    }
}

fn listing_output_uses_html(dest: &str) -> bool {
    dest.to_ascii_lowercase().ends_with(".html")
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
        let args = <crate::BasmArgs as cpclib_common::clap::Parser>::try_parse_from([
            "basm",
            entry.as_str()
        ])
        .unwrap();

        // The standalone-CLI shape: message still reaches real stdout,
        // just after parsing (not interleaved with it) - the pre-existing
        // guarantee, delivered through the new, safe mechanism.
        {
            let stdout = gag::BufferRedirect::stdout().unwrap();
            let o: Arc<dyn cpclib_asm::EnvEventObserver> = Arc::new(());
            crate::process(&args, o).unwrap();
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
            crate::process(&args, captured.clone()).unwrap();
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
