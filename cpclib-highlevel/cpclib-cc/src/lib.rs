//! A C compiler for the Amstrad CPC.
//!
//! The C files of a program are compiled together into one BASM source, which
//! BASM then assembles: see `PLAN.md` beside this crate for the whole design.

pub mod cli;
mod durations;
mod lines;

use std::sync::Arc;

use camino::{Utf8Path, Utf8PathBuf};
use clap::Parser;
use codespan_reporting::diagnostic::{Diagnostic as Shown, Label};
use codespan_reporting::files::SimpleFiles;
use codespan_reporting::term;
use cpclib_amsdos::{AmsdosError, AmsdosFileName, AmsdosHeader, AmsdosManagerMut};
use cpclib_asm::assembler::listing_output::SourceMapFile;
use cpclib_asm::{EnvEventObserver, EnvOptions, assemble_with_options};
use cpclib_basm::{BasmArgs, BasmError};
use cpclib_c_codegen::{Options as CodeOptions, Start, bank_file, generate, path_in_basm};
use cpclib_c_front::{Front, FrontOptions};
use cpclib_c_preproc::{Diagnostic, Options as PreprocOptions, Sources, preprocess, to_text};
use cpclib_disc::disc::Disc;
use cpclib_disc::edsk::Head;
use cpclib_disc::open_disc;
use lines::Lines;

/// The headers that come with the compiler
pub const HEADERS: &[(&str, &str)] = &[
    ("cpc/files.h", include_str!("../include/cpc/files.h")),
    ("cpc/firmware.h", include_str!("../include/cpc/firmware.h")),
    ("cpc/hardware.h", include_str!("../include/cpc/hardware.h")),
    ("cpc/types.h", include_str!("../include/cpc/types.h")),
    ("stdbool.h", include_str!("../include/stdbool.h")),
    ("stddef.h", include_str!("../include/stddef.h")),
    ("stdint.h", include_str!("../include/stdint.h")),
    ("stdio.h", include_str!("../include/stdio.h")),
    ("string.h", include_str!("../include/string.h"))
];

/// How the files we write begin
const HEADER: &str = "; Made by cpcc";

/// The last byte a program can use when the firmware and AMSDOS are there
const LAST_WITH_FIRMWARE: u16 = 0xA67B;
/// The same without them: the stack is above
const LAST_WITHOUT_FIRMWARE: u16 = 0xBEFF;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An error in the C files, already displayed as it has to be
    #[error("{0}")]
    Source(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{asm} cannot be assembled.\n{message}")]
    Assembler { asm: Utf8PathBuf, message: String },
    #[error(
        "{0} exists and was not made by cpcc, which needs that name for the assembly source: \
         choose another name for the output"
    )]
    WouldOverwrite(Utf8PathBuf),
    #[error("{0}")]
    Usage(String)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// The BASM source
    Asm,
    Snapshot,
    /// A disc with the program, for `RUN"`
    Disc,
    /// The bytes alone
    Binary
}

impl Target {
    pub fn from_path(path: &Utf8Path) -> Option<Self> {
        Some(match path.extension()?.to_ascii_lowercase().as_str() {
            "asm" => Self::Asm,
            "sna" => Self::Snapshot,
            "dsk" => Self::Disc,
            "bin" => Self::Binary,
            _ => return None
        })
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    pub inputs: Vec<Utf8PathBuf>,
    pub include_dirs: Vec<Utf8PathBuf>,
    pub defines: Vec<String>,
    pub org: u16,
    /// Use the registers for the variables, and simplify the code
    pub optimise: bool,
    /// Evaluate what is possible while compiling
    pub evaluate: bool,
    /// A file to write for the debugger: the addresses of the lines
    pub source_map: Option<Utf8PathBuf>,
    /// A file whose text is this one, and not the one of the disc
    pub unsaved: Option<(Utf8PathBuf, String)>,
    pub colour: bool
}

impl Default for Options {
    fn default() -> Self {
        Self {
            inputs: Vec::new(),
            include_dirs: Vec::new(),
            defines: Vec::new(),
            org: 0x4000,
            optimise: true,
            evaluate: true,
            source_map: None,
            unsaved: None,
            colour: false
        }
    }
}

impl Options {
    fn preprocessor(&self) -> PreprocOptions {
        PreprocOptions {
            include_dirs: self.include_dirs.clone(),
            defines: self.defines.clone(),
            embedded: HEADERS.to_vec(),
            unsaved: self.unsaved.clone()
        }
    }
}

/// What a compilation has to say besides its result
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub warnings: Vec<String>,
    /// The functions expected from the assembly: their name there, and what to say
    /// when it does not have them
    expected: Vec<(String, String)>,
    /// The files of its banks
    banks: Vec<String>,
    /// Where the lines of the assembly come from
    lines: Lines
}

/// Show an error with the lines it is about
fn show(diagnostic: &Diagnostic, sources: &Sources, is_error: bool, colour: bool) -> String {
    if sources.0.is_empty() {
        return diagnostic.message.clone();
    }
    let mut files = SimpleFiles::new();
    for source in &sources.0 {
        files.add(source.name.as_str(), &*source.text);
    }
    let range = |loc: cpclib_c_preproc::Loc| loc.start as usize..loc.end as usize;
    let mut shown = if is_error {
        Shown::error()
    }
    else {
        Shown::warning()
    }
    .with_message(&diagnostic.message);
    // an error about the program as a whole has no place
    if diagnostic.loc != Default::default() {
        shown = shown.with_label(Label::primary(
            diagnostic.loc.file as usize,
            range(diagnostic.loc)
        ));
    }
    for (loc, message) in &diagnostic.notes {
        shown = shown
            .with_label(Label::secondary(loc.file as usize, range(*loc)).with_message(message));
    }
    let mut out = term::termcolor::Buffer::no_color();
    if colour {
        out = term::termcolor::Buffer::ansi();
    }
    match term::emit_to_write_style(&mut out, &term::Config::default(), &files, &shown) {
        Ok(()) => String::from_utf8_lossy(out.as_slice()).into_owned(),
        Err(_) => diagnostic.message.clone()
    }
}

/// Whether BASM understands something else than a label. It is asked to use it in
/// the ways the generated code does.
fn is_reserved(name: &str) -> bool {
    // BASM would take `ld hl,b` for a label, and we could take it for a register
    const REGISTERS: [&str; 20] = [
        "a", "b", "c", "d", "e", "h", "l", "i", "r", "af", "bc", "de", "hl", "sp", "ix", "iy",
        "ixh", "ixl", "iyh", "iyl"
    ];
    if REGISTERS.contains(&&*name.to_ascii_lowercase()) {
        return true;
    }
    let source = format!(" org #1234\n{name}: nop\n ld hl,{name}\n ld a,({name})\n call {name}\n");
    let expected = [0x00, 0x21, 0x34, 0x12, 0x3A, 0x34, 0x12, 0xCD, 0x34, 0x12];
    !matches!(assemble_with_options(&source, EnvOptions::default()), Ok((bytes, _)) if bytes == expected)
}

/// The prefix of the `static` names of a file
fn unit_name(path: &Utf8Path) -> String {
    let name: String = path
        .file_stem()
        .unwrap_or("unit")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if name.starts_with(|c: char| c.is_ascii_digit()) {
        format!("_{name}")
    }
    else {
        name
    }
}

/// Only preprocess the files
pub fn preprocess_only(options: &Options) -> Result<String, Error> {
    let mut sources = Sources::default();
    let mut out = String::new();
    for input in &options.inputs {
        let (tokens, _) = preprocess(input, &mut sources, &options.preprocessor())
            .map_err(|e| Error::Source(show(&e, &sources, true, options.colour)))?;
        out.push_str(&to_text(&tokens));
    }
    Ok(out)
}

/// An error or a warning, and where it is
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub is_error: bool,
    pub message: String,
    /// The file, as it has been found
    pub file: String,
    /// The bytes it is about, in the text of this file
    pub range: std::ops::Range<usize>
}

/// Say what is wrong in the C files, without building anything
pub fn check(options: &Options) -> Vec<Found> {
    with_big_stack(|| check_here(options))
}

fn check_here(options: &Options) -> Vec<Found> {
    let mut sources = Sources::default();
    let mut warnings = Vec::new();
    let output = Utf8Path::new("check.asm");
    let result = translate(options, Target::Asm, output, &mut sources, &mut warnings);
    let found = |diagnostic: &Diagnostic, is_error| {
        let loc = diagnostic.loc;
        Found {
            is_error,
            message: diagnostic.message.clone(),
            file: sources
                .0
                .get(loc.file as usize)
                .map(|s| s.name.clone())
                .unwrap_or_default(),
            range: loc.start as usize..loc.end as usize
        }
    };
    let mut all: Vec<Found> = warnings.iter().map(|w| found(w, false)).collect();
    match result {
        Ok(_) => {},
        Err(Problem::InC(error)) => all.push(found(&error, true)),
        Err(Problem::Other(error)) => {
            all.push(found(
                &Diagnostic::new(Default::default(), error.to_string()),
                true
            ));
        }
    }
    all
}

enum Problem {
    InC(Diagnostic),
    Other(Error)
}

impl From<Diagnostic> for Problem {
    fn from(error: Diagnostic) -> Self {
        Problem::InC(error)
    }
}

impl From<Error> for Problem {
    fn from(error: Error) -> Self {
        Problem::Other(error)
    }
}

/// The BASM source of the program, with what the optimiser has done. `output` is what it is
/// going to build.
pub fn compile(
    options: &Options,
    target: Target,
    output: &Utf8Path
) -> Result<(String, Report), Error> {
    let mut sources = Sources::default();
    translate(options, target, output, &mut sources, &mut Vec::new()).map_err(|problem| {
        match problem {
            Problem::InC(error) => Error::Source(show(&error, &sources, true, options.colour)),
            Problem::Other(error) => error
        }
    })
}

fn translate(
    options: &Options,
    target: Target,
    output: &Utf8Path,
    sources: &mut Sources,
    warnings: &mut Vec<Diagnostic>
) -> Result<(String, Report), Problem> {
    if options.inputs.is_empty() {
        return Err(Error::Usage("no C file is given".into()).into());
    }
    let mut front = Front::new(FrontOptions {
        is_reserved: Box::new(is_reserved),
        evaluate: options.evaluate
    });
    let mut units: Vec<String> = Vec::new();
    for input in &options.inputs {
        let (tokens, unit_warnings) = preprocess(input, sources, &options.preprocessor())?;
        warnings.extend(unit_warnings);
        let mut unit = unit_name(input);
        while units.contains(&unit) {
            unit.push('_');
        }
        front.add_unit(&unit, &tokens)?;
        units.push(unit);
    }
    let (mut program, program_warnings) = front.finish()?;
    warnings.extend(program_warnings);
    let sources = &*sources;
    if program.durations.iter().any(|d| d.at.is_none()) {
        // BASM will complain of those it cannot read
        let assembly: Vec<String> = program
            .asm_files
            .iter()
            .filter_map(|file| fs_err::read_to_string(&**file).ok())
            .collect();
        for duration in program.durations.iter_mut().filter(|d| d.at.is_none()) {
            duration.is_trusted =
                durations::is_trusted(&duration.name, &assembly).map_err(Error::Source)?;
        }
    }
    let mut report = Report {
        lines: Lines::default(),
        banks: Vec::new(),
        warnings: warnings
            .iter()
            .map(|w| show(w, sources, false, options.colour))
            .collect(),
        expected: program
            .externals
            .iter()
            .map(|f| {
                let error = Diagnostic::new(
                    f.loc,
                    format!(
                        "`{}` is used, but neither the C nor the assembly files have it",
                        f.c_name
                    )
                );
                (
                    f.name.to_string(),
                    show(&error, sources, true, options.colour)
                )
            })
            .collect()
    };

    let bare = program
        .functions
        .iter()
        .any(|f| &*f.name == "main" && f.bare);
    let generated = generate(
        &program,
        sources,
        &CodeOptions {
            org: options.org,
            start: match target {
                Target::Binary => Start::Call,
                // the firmware resets the machine when what `RUN"` has started ends
                _ => Start::Forever
            },
            disconnect_roms: matches!(target, Target::Snapshot | Target::Asm),
            bank_files: (target == Target::Disc).then(|| amsdos_name(output)),
            optimise: options.optimise,
            duration_of: durations::duration_of
        }
    )?;

    let inputs: Vec<&str> = options.inputs.iter().map(|i| i.as_str()).collect();
    let mut out = format!("{HEADER} from {}\n", inputs.join(", "));
    if matches!(target, Target::Snapshot | Target::Asm) {
        // the firmware of a 6128 is there, and initialised
        out.push_str("    snainit \"inner://cpc6128.sna\"\n");
        // without the ROMs, as when a disc starts it: the program may be under #4000.
        // The firmware keeps in C' what it gives back to the Gate Array.
        out.push_str("    snaset GA_ROMCFG, #8d\n    snaset Z80_BCX, #7f8d\n");
    }
    out.push_str(&generated.code);
    out.push_str("\n    ; noopt:begin\n");
    out.push_str(&generated.rest);
    if target == Target::Binary && !generated.banks.is_empty() {
        return Err(Error::Usage(format!(
            "{output}: a .bin has no room for what is in a `__bank`; build a .sna or a .dsk"
        ))
        .into());
    }
    let disc = path_in_basm(output.as_str());
    // the firmware has to be there to load the banks
    let last = if bare && (generated.banks.is_empty() || target != Target::Disc) {
        LAST_WITHOUT_FIRMWARE
    }
    else {
        LAST_WITH_FIRMWARE
    };
    out.push_str("__program_end:\n");
    out.push_str(&format!(
        "    assert __program_end <= #{:04x}, \"the program is too big\"\n",
        last + 1
    ));
    if !generated.banks.is_empty() {
        out.push_str(
            "    assert __start >= #8000 || __program_end <= #4000, \"a bank takes the place of \
             #4000-#7fff: use --org 0x8000, or a program that ends before #4000\"\n"
        );
    }
    out.push_str("    run __start\n");
    if target == Target::Disc {
        out.push_str(&format!(
            "    save \"{}.BIN\", __start, __program_end-__start, DSK, \"{disc}\"\n",
            amsdos_name(output)
        ));
    }
    out.push_str("    ; noopt:end\n");
    for bank in &generated.banks {
        let number = bank.number;
        out.push_str(&format!("\n    bank #{number:02x}\n    org #4000\n"));
        out.push_str(&bank.code);
        out.push_str("\n    ; noopt:begin\n");
        out.push_str(&bank.data);
        out.push_str(&format!(
            "__bank_{number:02x}_end:\n    assert __bank_{number:02x}_end <= #8000, \"the bank \
             #{number:02X} is too big\"\n"
        ));
        if target == Target::Disc {
            let file = bank_file(&amsdos_name(output), number);
            out.push_str(&format!(
                "    save \"{file}\", #4000, __bank_{number:02x}_end-#4000, DSK, \"{disc}\"\n"
            ));
            report.banks.push(file);
        }
        out.push_str("    ; noopt:end\n");
    }
    report.lines = Lines::new(&out, sources);
    Ok((out, report))
}

/// Eight capitals or digits
fn amsdos_name(path: &Utf8Path) -> String {
    let name: String = path
        .file_stem()
        .unwrap_or_default()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect();
    if name.is_empty() {
        "PROGRAM".into()
    }
    else {
        name.to_ascii_uppercase()
    }
}

fn assemble(
    asm: &Utf8Path,
    target: Target,
    output: &Utf8Path,
    lines: &Lines,
    source_map: Option<&Utf8Path>
) -> Result<(), Error> {
    let mut args = vec!["basm", asm.as_str()];
    match target {
        Target::Asm | Target::Disc => {},
        Target::Snapshot => args.extend(["--snapshot", "-o", output.as_str()]),
        Target::Binary => args.extend(["-o", output.as_str()])
    }
    if let Some(source_map) = source_map {
        args.extend(["--sourcemap", source_map.as_str()]);
    }
    let args = BasmArgs::try_parse_from(args).map_err(|e| Error::Usage(e.to_string()))?;
    let observer: Arc<dyn EnvEventObserver> = Arc::new(());
    let on_error = |e: BasmError| {
        Error::Assembler {
            asm: asm.to_owned(),
            message: e.to_string()
        }
    };
    let (listing, parse_options) = cpclib_basm::parse(&args).map_err(on_error)?;
    let mut env = cpclib_basm::assemble(&args, &listing, parse_options, observer).map_err(|e| {
        on_error(BasmError::ErrorWithListing {
            error: Box::new(e),
            listing: Box::new(listing)
        })
    })?;
    if target == Target::Snapshot
        && let Some(mut map) = env.source_map()
    {
        lines.apply(&mut map, asm);
        env.replace_source_lines_in_snapshot(&map);
    }
    cpclib_basm::save(&args, &env).map_err(on_error)?;
    if let Some(path) = source_map {
        let mut file = SourceMapFile::from_json(&fs_err::read_to_string(path)?)
            .expect("BASM has just written it");
        lines.apply(&mut file.map, asm);
        fs_err::write(
            path,
            serde_json::to_string(&file).map_err(std::io::Error::from)?
        )?;
    }
    Ok(())
}

/// Erase the program a previous build has put on this disc
fn erase_from_disc(output: &Utf8Path, banks: &[String]) -> Result<(), Error> {
    let on_disc = |e: String| Error::Usage(format!("{output}: {e}"));
    let program = format!("{}.BIN", amsdos_name(output));
    let mut disc = open_disc(output, true).map_err(on_disc)?;
    for name in std::iter::once(&program).chain(banks) {
        let name = AmsdosFileName::try_from(name).map_err(|e| on_disc(e.to_string()))?;
        match AmsdosManagerMut::new_from_disc(&mut disc, Head::A).erase_file(name, false) {
            Ok(()) | Err(AmsdosError::FileDoesNotExist(_)) => {},
            Err(e) => return Err(on_disc(e.to_string()))
        }
    }
    disc.save(output).map_err(on_disc)
}

/// BASM decides by itself whether its messages have colours
fn without_colours(text: &str) -> String {
    let mut parts = text.split("\x1b[");
    let mut result = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        result.push_str(part.split_once('m').map_or(part, |(_, rest)| rest));
    }
    result
}

/// Say in terms of C what BASM has not found
fn explain(error: Error, report: &Report) -> Error {
    if let Error::Assembler { message, .. } = &error {
        let message = without_colours(message);
        for (name, explanation) in &report.expected {
            if message
                .lines()
                .any(|l| l.trim_end().ends_with(&format!("Unknown symbol: {name}")))
            {
                return Error::Source(explanation.clone());
            }
        }
    }
    error
}

/// BASM supposes that a file begins with an AMSDOS header when the length written in this header
/// is right, which may happen to any text
fn avoid_header(source: &mut String) {
    if source.len() >= 128
        && AmsdosHeader::from_buffer(source.as_bytes()).file_length() as usize + 128 == source.len()
    {
        source.push('\n');
    }
}

/// Whether we can write our assembly source there
fn check_overwrite(asm: &Utf8Path) -> Result<(), Error> {
    match fs_err::read(asm) {
        Ok(bytes) if !bytes.starts_with(HEADER.as_bytes()) => {
            Err(Error::WouldOverwrite(asm.to_owned()))
        },
        _ => Ok(())
    }
}

/// Build `output`, whose extension says what it is. The assembly source is always
/// written, beside it.
pub fn build(options: &Options, output: &Utf8Path) -> Result<Report, Error> {
    with_big_stack(|| build_here(options, output))
}

/// The parser of BASM needs it
fn with_big_stack<T: Send>(run: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(1024 * 1024 * 1024)
            .spawn_scoped(scope, run)
            .expect("a thread can be started")
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

fn build_here(options: &Options, output: &Utf8Path) -> Result<Report, Error> {
    let target = Target::from_path(output).ok_or_else(|| {
        Error::Usage(format!(
            "{output}: the extension must be .sna, .dsk, .bin or .asm"
        ))
    })?;
    let asm = output.with_extension("asm");
    check_overwrite(&asm)?;
    let (mut source, report) = compile(options, target, output)?;
    avoid_header(&mut source);
    fs_err::write(&asm, source)?;
    if target != Target::Asm {
        // BASM adds our file to a disc that exists, but does not replace it
        let previous = match target {
            Target::Disc if output.exists() => Some(fs_err::read(output)?),
            _ => None
        };
        if previous.is_some() {
            erase_from_disc(output, &report.banks)?;
        }
        let source_map = options.source_map.as_deref();
        if let Err(error) = assemble(&asm, target, output, &report.lines, source_map) {
            if let Some(previous) = previous {
                fs_err::write(output, previous)?;
            }
            return Err(explain(error, &report));
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_source_looks_like_a_file_with_a_header() {
        // `  ` is 0x2020
        let mut source = " ".repeat(0x2020 + 128);
        avoid_header(&mut source);
        assert_eq!(source.len(), 0x2020 + 129);
        avoid_header(&mut source);
        assert_eq!(source.len(), 0x2020 + 129);
    }

    #[test]
    fn a_missing_function_is_explained_with_colours_too() {
        let report = Report {
            lines: Lines::default(),
            banks: Vec::new(),
            warnings: Vec::new(),
            expected: vec![("load_file".into(), "in C".into())]
        };
        // as BASM writes it on a terminal
        let message = "\x1b[0m\x1b[1m\x1b[38;5;9merror\x1b[0m\x1b[1m: Unknown symbol: load_file\x1b[0m\n  ...";
        let error = Error::Assembler {
            asm: "out.asm".into(),
            message: message.into()
        };
        assert!(matches!(explain(error, &report), Error::Source(text) if text == "in C"));
    }
}
