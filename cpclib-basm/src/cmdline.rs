//! The command line of `basm`.

use cpclib_asm::assembler::listing_output::{
    DEFAULT_LISTING_LINE_TEMPLATE, ListingAddressRadix, ListingOutputFormat,
    ListingSourceFileOutputMode
};
use cpclib_asm::preamble::symbols_output::SymbolOutputFormat;
use cpclib_asm::preamble::*;
use cpclib_common::clap::builder::PossibleValuesParser;
use cpclib_common::clap::{
    self, ArgAction, ArgGroup, Command, CommandFactory, Parser, ValueEnum, ValueHint
};
use cpclib_common::clap_parse_number;
use enumflags2::BitFlags;

use crate::built_info;
use crate::embedded::EmbeddedFiles;

const LISTING_TEMPLATE_HELP: &str = "Template used to render listing lines. When omitted, the default template is:\n\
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
If a placeholder appears multiple times in the template, only the first occurrence is rendered and subsequent occurrences are ignored.";

/// Benediction ASM -- z80 assembler that mainly targets Amstrad CPC
#[derive(Parser, Clone, Debug)]
#[command(
    name = "basm",
    author = "Krusty/Benediction",
    version = built_info::PKG_VERSION,
    after_help = "Still a Work In Progress assembler",
    group(ArgGroup::new("ANY_OUTPUT").args(["db_list", "output"])),
    // only one type of header can be provided
    group(ArgGroup::new("HEADER").args(["binary_header", "basic_header"])),
    // only one type of output can be provided
    group(ArgGroup::new("ARTEFACT_TYPE").args(["binary_header", "basic_header", "snapshot", "cpr"])),
    group(ArgGroup::new("ANY_INPUT").args(["inline", "input", "list_embedded", "view_embedded"]))
)]
pub struct BasmArgs {
    /// Z80 code is provided inline
    #[arg(long, value_name = "INLINE")]
    pub inline: Option<String>,

    /// Input file to read.
    #[arg(value_name = "INPUT", value_hint = ValueHint::FilePath)]
    pub input: Option<String>,

    /// Write a db list on screen (usefull to get the value of an opcode)
    #[arg(long = "db")]
    pub db_list: bool,

    /// Filename of the listing output.
    #[arg(long = "lst", value_name = "LISTING_OUTPUT", value_hint = ValueHint::FilePath)]
    pub listing_output: Option<String>,

    /// Filename of the source map output (JSON).
    ///
    /// Records which address every source line was assembled to, with its columns and page, plus the symbol table. A debugger given this file does not have to assemble the program again to know where its lines went.
    #[arg(long = "sourcemap", value_name = "SOURCE_MAP_OUTPUT", value_hint = ValueHint::FilePath)]
    pub source_map_output: Option<String>,

    /// Template used to render listing lines
    #[arg(
        long = "lst-template",
        value_name = "LISTING_LINE_TEMPLATE",
        long_help = LISTING_TEMPLATE_HELP,
        default_value = DEFAULT_LISTING_LINE_TEMPLATE,
        requires = "listing_output"
    )]
    pub listing_line_template: String,

    /// How source file names are rendered in listing output
    #[arg(
        long = "lst-source-mode",
        value_name = "LISTING_SOURCE_MODE",
        value_enum,
        default_value = "header",
        requires = "listing_output"
    )]
    pub listing_source_mode: SourceMode,

    /// Radix used to format listing addresses
    #[arg(
        long = "lst-address-radix",
        value_name = "LISTING_ADDRESS_RADIX",
        value_enum,
        default_value = "hex",
        requires = "listing_output"
    )]
    pub listing_address_radix: AddressRadix,

    /// Number of machine-code bytes emitted per listing line
    #[arg(
        long = "lst-bytes-per-line",
        value_name = "LISTING_BYTES_PER_LINE",
        value_parser = clap_parse_number::<usize>,
        requires = "listing_output"
    )]
    pub listing_bytes_per_line: Option<usize>,

    /// Hide source line numbers in listing output
    #[arg(long = "lst-no-line-numbers", requires = "listing_output")]
    pub listing_no_line_numbers: bool,

    /// Hide physical address column in listing output
    #[arg(long = "lst-no-physical-address", requires = "listing_output")]
    pub listing_no_physical_address: bool,

    /// Filename to store the remu file used by Ace to import label and debug information
    #[arg(long = "remu", alias = "ace", value_name = "REMU_OUTPUT", value_hint = ValueHint::FilePath)]
    pub remu_output: Option<String>,

    /// Filename to stare the WABP file use to provide Winape breakpoints
    #[arg(long = "wabp", value_name = "WABP_OUTPUT", value_hint = ValueHint::FilePath)]
    pub wabp_output: Option<String>,

    /// Breakpoints are stored as opcodes (mainly interesting for winape emulation)
    #[arg(long = "breakpoint-as-opcode")]
    pub breakpoint_as_opcodes: bool,

    /// Labels named BRK... (or @BRK..., or a local .BRK...) are not breakpoints (by default they are, as in rasm)
    #[arg(long)]
    pub no_brk_labels: bool,

    /// Filename of the output symbols file.
    #[arg(long = "sym", value_name = "SYMBOLS_OUTPUT", value_hint = ValueHint::FilePath)]
    pub symbols_output: Option<String>,

    /// Format of the output symbols file
    #[arg(
        long = "sym_kind",
        value_name = "SYMBOLS_KIND",
        value_enum,
        default_value = "basm"
    )]
    pub symbols_kind: SymbolsKind,

    /// Filename of the output.
    #[arg(
        short,
        long,
        value_name = "OUTPUT",
        num_args = 1,
        value_hint = ValueHint::FilePath,
        allow_hyphen_values = true
    )]
    pub output: Option<String>,

    /// Request a Basic header (the very first instruction has to be the LOCOMOTIVE directive).
    #[arg(long = "basic", alias = "basicheader")]
    pub basic_header: bool,

    /// Request a binary header
    #[arg(long = "binary", aliases = ["header", "binaryheader"])]
    pub binary_header: bool,

    /// Generate a CPR
    #[arg(long = "cartridge", alias = "cpr", requires = "output")]
    pub cpr: bool,

    /// Generate a snapshot
    #[arg(long, alias = "sna", conflicts_with = "cpr")]
    pub snapshot: bool,

    /// Deactivate some snapshot chunks (comma separated)
    #[arg(
        long = "nochunk",
        value_name = "CODE",
        value_delimiter = ',',
        action = ArgAction::Set,
        num_args = 1,
        value_parser = ["BRKC", "BRKS", "REMU", "SRCL", "SYMB"]
    )]
    pub no_sna_chunks: Vec<String>,

    /// Configure the assembler to be case insensitive.
    #[arg(short = 'i', long)]
    pub case_insensitive: bool,

    /// Do not generate warnings
    #[arg(long, alias = "no-warnings")]
    pub disable_warnings: bool,

    /// Disable one specific class of warning, without disabling the others (repeatable)
    #[arg(
        long = "disable-warning",
        value_name = "DISABLE_WARNING_CATEGORY",
        value_enum,
        num_args = 1
    )]
    pub disabled_warnings: Vec<Warning>,

    /// Expect directives to by prefixed with a dot
    #[arg(short = 'd', long = "directives-prefixed-by-dot")]
    pub dotted_directives: bool,

    /// Provide additional directories used to search files
    #[arg(
        short = 'I',
        long = "include",
        value_name = "INCLUDE_DIRECTORIES",
        num_args = 1,
        value_hint = ValueHint::DirPath
    )]
    pub include_directories: Vec<String>,

    /// Provide a symbol with its value (default set to 1)
    #[arg(
        short = 'D',
        long = "define",
        value_name = "DEFINE_SYMBOL",
        num_args = 1
    )]
    pub defined_symbols: Vec<String>,

    /// By default (void) is mandatory on macro without parameters. This option disable this behavior
    #[arg(long)]
    pub no_forced_void: bool,

    /// Trace more information to help debug
    #[arg(long)]
    pub debug: bool,

    /// Assemble normally but write nothing to disk (no output/listing/symbols file, no BUILDSNA/BUILDCPR, no SAVE/WRITE) and never upload to a real M4. Useful to check a file compiles without producing/touching any output.
    #[arg(long)]
    pub dry_run: bool,

    /// Forbid memory override (convert warnings to errors)
    #[arg(long, alias = "no-override")]
    pub forbid_memory_override: bool,

    /// Override file when already stored in a disc
    #[arg(long = "override")]
    pub override_file: bool,

    /// Backup an existing file when saved on disc
    #[arg(long, conflicts_with = "override_file")]
    pub backup: bool,

    /// A disc built by SAVE is double sided (two AMSDOS sides, each with its own catalog; the last argument of SAVE selects the side: 0 or 1). Without this option, the disc is double sided only when the first file saved goes to its side 1
    #[arg(long)]
    pub double_sided_disc: bool,

    /// Main source is at ORGAMS format
    #[arg(long)]
    pub orgams: bool,

    /// Provide the IP address of the M4
    #[cfg(feature = "xferlib")]
    #[arg(long = "m4", value_name = "TO_M4")]
    pub m4: Option<String>,

    /// Load symbols from the given file
    #[arg(short = 'l', value_name = "LOAD_SYMBOLS", num_args = 1)]
    pub load_symbols: Vec<String>,

    /// Warning are considered to be errors
    #[arg(long = "Werror")]
    pub werror: bool,

    /// Show a progress bar.
    #[arg(long)]
    pub progress: bool,

    /// List the embedded files
    #[arg(long)]
    pub list_embedded: bool,

    /// Display one specific embedded file
    #[arg(
        long,
        value_name = "VIEW_EMBEDDED",
        num_args = 1,
        value_parser = embedded_files_parser()
    )]
    pub view_embedded: Option<String>
}

/// The classes of warnings that can be disabled one by one.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Warning {
    FakeInstruction,
    RedundantAccumulatorPrefix,
    OverrideMemory,
    Overflow,
    RealValueTruncated
}

impl From<Warning> for WarningCategory {
    fn from(warning: Warning) -> Self {
        match warning {
            Warning::FakeInstruction => Self::FakeInstruction,
            Warning::RedundantAccumulatorPrefix => Self::RedundantAccumulatorPrefix,
            Warning::OverrideMemory => Self::OverrideMemory,
            Warning::Overflow => Self::Overflow,
            Warning::RealValueTruncated => Self::PrecisionLoss
        }
    }
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymbolsKind {
    Winape,
    Basm
}

impl From<SymbolsKind> for SymbolOutputFormat {
    fn from(kind: SymbolsKind) -> Self {
        match kind {
            SymbolsKind::Winape => Self::Winape,
            SymbolsKind::Basm => Self::Basm
        }
    }
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressRadix {
    Hex,
    Dec
}

impl From<AddressRadix> for ListingAddressRadix {
    fn from(radix: AddressRadix) -> Self {
        match radix {
            AddressRadix::Hex => Self::Hex,
            AddressRadix::Dec => Self::Dec
        }
    }
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceMode {
    None,
    Header,
    #[value(name = "filemap")]
    FileMap
}

impl From<SourceMode> for ListingSourceFileOutputMode {
    fn from(mode: SourceMode) -> Self {
        match mode {
            SourceMode::None => Self::None,
            SourceMode::Header => Self::Header,
            SourceMode::FileMap => Self::FileMap
        }
    }
}

fn embedded_files_parser() -> PossibleValuesParser {
    // (clap wants the names for ever: they are made once)
    static NAMES: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| {
        EmbeddedFiles::iter()
            .map(|name| name.into_owned())
            .collect()
    });
    PossibleValuesParser::new(NAMES.iter().map(String::as_str))
}

/// Build the clap Command for basm
pub fn build_args_parser() -> Command {
    BasmArgs::command()
}

impl BasmArgs {
    /// Collect every `--disable-warning <category>` value into a `BitFlags` -
    /// shared by `parse` (needs it for `ParserOptions`, since `FakeInstruction`/
    /// `RedundantAccumulatorPrefix` are detected in the parser itself) and
    /// `assemble` (needs it for `AssemblingOptions`, for `OverrideMemory`/
    /// `Overflow` - only known at real assemble time).
    pub(crate) fn disabled_warning_categories(&self) -> BitFlags<WarningCategory> {
        self.disabled_warnings
            .iter()
            .map(|&warning| WarningCategory::from(warning))
            .collect()
    }

    pub(crate) fn listing_format(&self) -> ListingOutputFormat {
        let mut format = ListingOutputFormat::default();

        format.listing_line_template = self.listing_line_template.clone();
        format.address_radix = self.listing_address_radix.into();
        format.source_file_output_mode = self.listing_source_mode.into();
        if let Some(bytes_per_line) = self.listing_bytes_per_line {
            format.bytes_per_line = bytes_per_line;
        }
        if self.listing_no_line_numbers {
            format.show_line_numbers = false;
        }
        if self.listing_no_physical_address {
            format.show_physical_address = false;
        }
        format
    }

    /// The address of the M4 to send the result to.
    pub(crate) fn m4(&self) -> Option<&str> {
        #[cfg(feature = "xferlib")]
        {
            self.m4.as_deref()
        }
        #[cfg(not(feature = "xferlib"))]
        {
            None
        }
    }
}
