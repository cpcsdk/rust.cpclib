//! A C compiler for the Amstrad CPC.
//!
//! The C files of a program are compiled together into one BASM source, which
//! BASM then assembles: see `PLAN.md` beside this crate for the whole design.

pub mod cli;

use std::sync::Arc;

use camino::{Utf8Path, Utf8PathBuf};
use clap::Parser;
use codespan_reporting::diagnostic::{Diagnostic as Shown, Label};
use codespan_reporting::files::SimpleFiles;
use codespan_reporting::term;
use cpclib_asm::{EnvEventObserver, EnvOptions, assemble_with_options};
use cpclib_basm::BasmArgs;
use cpclib_basmopt::OptimizationGoal;
use cpclib_c_codegen::{Options as CodeOptions, Start, generate};
use cpclib_c_front::{Front, FrontOptions};
use cpclib_c_preproc::{Diagnostic, Options as PreprocOptions, Sources, preprocess, to_text};

/// The headers that come with the compiler
pub const HEADERS: &[(&str, &str)] = &[
    ("cpc/firmware.h", include_str!("../include/cpc/firmware.h")),
    ("cpc/hardware.h", include_str!("../include/cpc/hardware.h")),
    ("cpc/types.h", include_str!("../include/cpc/types.h")),
    ("stdbool.h", include_str!("../include/stdbool.h")),
    ("stddef.h", include_str!("../include/stddef.h")),
    ("stdint.h", include_str!("../include/stdint.h")),
    ("stdio.h", include_str!("../include/stdio.h")),
    ("string.h", include_str!("../include/string.h"))
];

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
    #[error("The peephole optimiser has failed: {0}")]
    Optimiser(#[from] cpclib_basmopt::BasmOptError),
    #[error("{asm} cannot be assembled.\n{message}")]
    Assembler { asm: Utf8PathBuf, message: String },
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
    /// Apply the peephole rules to the assembly source
    pub optimise: bool,
    /// Evaluate what is possible while compiling
    pub evaluate: bool,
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
            colour: false
        }
    }
}

impl Options {
    fn preprocessor(&self) -> PreprocOptions {
        PreprocOptions {
            include_dirs: self.include_dirs.clone(),
            defines: self.defines.clone(),
            embedded: HEADERS.to_vec()
        }
    }
}

/// What a compilation has to say besides its result
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub warnings: Vec<String>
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

/// The BASM source of the program, not optimised yet. `output` is what it is
/// going to build.
pub fn compile(
    options: &Options,
    target: Target,
    output: &Utf8Path
) -> Result<(String, Report), Error> {
    if options.inputs.is_empty() {
        return Err(Error::Usage("no C file is given".into()));
    }
    let mut sources = Sources::default();
    let mut warnings = Vec::new();
    let mut front = Front::new(FrontOptions {
        is_reserved: Box::new(is_reserved),
        evaluate: options.evaluate
    });
    let mut units: Vec<String> = Vec::new();
    let result = (|| {
        for input in &options.inputs {
            let (tokens, unit_warnings) = preprocess(input, &mut sources, &options.preprocessor())?;
            warnings.extend(unit_warnings);
            let mut unit = unit_name(input);
            while units.contains(&unit) {
                unit.push('_');
            }
            front.add_unit(&unit, &tokens)?;
            units.push(unit);
        }
        front.finish()
    })();
    let program = result.map_err(|e| Error::Source(show(&e, &sources, true, options.colour)))?;
    let report = Report {
        warnings: warnings
            .iter()
            .map(|w| show(w, &sources, false, options.colour))
            .collect()
    };

    let bare = program
        .functions
        .iter()
        .any(|f| &*f.name == "main" && f.bare);
    let generated = generate(
        &program,
        &sources,
        &CodeOptions {
            org: options.org,
            start: match target {
                Target::Binary => Start::Call,
                // the firmware resets the machine when what `RUN"` has started ends
                _ => Start::Forever
            }
        }
    );

    let inputs: Vec<&str> = options.inputs.iter().map(|i| i.as_str()).collect();
    let mut out = format!("; Made by cpcc from {}\n", inputs.join(", "));
    if matches!(target, Target::Snapshot | Target::Asm) {
        // the firmware of a 6128 is there, and initialised
        out.push_str("    snainit \"inner://cpc6128.sna\"\n");
    }
    out.push_str(&generated.code);
    out.push_str("\n    ; noopt:begin\n");
    out.push_str(&generated.rest);
    let last = if bare {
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
    out.push_str("    run __start\n");
    if target == Target::Disc {
        out.push_str(&format!(
            "    save \"{}.BIN\", __start, __program_end-__start, DSK, \"{output}\"\n",
            amsdos_name(output)
        ));
    }
    out.push_str("    ; noopt:end\n");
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

/// Apply the safe rules of `basmopt` to an assembly file, until nothing changes.
/// What is between its `noopt` markers is left alone.
pub fn optimise(asm: &Utf8Path) -> Result<usize, Error> {
    let mut total = apply_rules(asm, OptimizationGoal::default(), |_| true)?;
    // The jumps come last, when the distances are known. `jr` is a rule for size,
    // as it is slower on other machines; it never is on a CPC.
    total += apply_rules(asm, OptimizationGoal::Size, |rule| rule == Some("jp2jr"))?;
    Ok(total)
}

fn apply_rules(
    asm: &Utf8Path,
    goal: OptimizationGoal,
    wanted: impl Fn(Option<&str>) -> bool
) -> Result<usize, Error> {
    const MAX_PASSES: usize = 8;
    let options = cpclib_basmopt::Options {
        goal,
        ..Default::default()
    };
    let mut total = 0;
    for _ in 0..MAX_PASSES {
        let outcome = cpclib_basmopt::analyze_file(asm, &options)?;
        let safe: Vec<_> = outcome
            .suggestions
            .iter()
            .filter(|s| !s.bulk_unsafe && wanted(s.rule_name.as_deref()))
            .cloned()
            .collect();
        if safe.is_empty() {
            break;
        }
        let source = cpclib_basmopt::apply_fixes(&outcome.source, &safe);
        if source == outcome.source {
            break;
        }
        total += safe.len();
        fs_err::write(asm, source)?;
    }
    Ok(total)
}

fn assemble(asm: &Utf8Path, target: Target, output: &Utf8Path) -> Result<(), Error> {
    let mut args = vec!["basm", asm.as_str()];
    match target {
        Target::Asm | Target::Disc => {},
        Target::Snapshot => args.extend(["--snapshot", "-o", output.as_str()]),
        Target::Binary => args.extend(["-o", output.as_str()])
    }
    let args = BasmArgs::try_parse_from(args).map_err(|e| Error::Usage(e.to_string()))?;
    let observer: Arc<dyn EnvEventObserver> = Arc::new(());
    cpclib_basm::process(&args, observer).map_err(|e| {
        Error::Assembler {
            asm: asm.to_owned(),
            message: e.to_string()
        }
    })?;
    Ok(())
}

/// Build `output`, whose extension says what it is. The assembly source is always
/// written, beside it.
pub fn build(options: &Options, output: &Utf8Path) -> Result<Report, Error> {
    let target = Target::from_path(output).ok_or_else(|| {
        Error::Usage(format!(
            "{output}: the extension must be .sna, .dsk, .bin or .asm"
        ))
    })?;
    let (source, report) = compile(options, target, output)?;
    let asm = output.with_extension("asm");
    fs_err::write(&asm, source)?;
    if options.optimise {
        optimise(&asm)?;
    }
    if target != Target::Asm {
        // BASM adds its file to a disc that exists
        if target == Target::Disc && output.exists() {
            fs_err::remove_file(output)?;
        }
        assemble(&asm, target, output)?;
    }
    Ok(report)
}
