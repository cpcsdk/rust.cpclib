//! The command lines of `img2cpc` and `cpc2img`, and the palette options they share with `fade`.

use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::{
    Arg, ArgGroup, ArgMatches, Args, Command, CommandFactory, FromArgMatches, Parser, Subcommand
};
use cpclib::Ink;
use cpclib::common::camino::Utf8PathBuf;
use cpclib::common::{
    clap, clap_parse_any_positive_number, clap_parse_number, existing_utf8pathbuf_value_parser
};
use cpclib::image::asic::AsicColor;
use cpclib::image::convert::palette_select::PaletteAlgorithm;
use cpclib::image::convert::{DitherAlgorithm, ResizeFilter};
use cpclib::image::transfer::SpriteEncoding;
use cpclib_image::color::AnyColor;

use crate::built_info;

pub fn clap_parse_ink_or_color(arg: &str) -> Result<AnyColor, String> {
    let nb = clap_parse_any_positive_number(arg)?;

    // (`0` alone is the black ink, that any machine has)
    if arg != "0" && arg.starts_with(['&', '0', '#']) {
        if nb > 0xFFF {
            Err(format!(
                "{nb} is not a valid 12-bit colour value for Amstrad plus"
            ))
        }
        else {
            let red = ((nb >> 8) & 0xF) as u8;
            let green = ((nb >> 4) & 0xF) as u8;
            let blue = (nb & 0xF) as u8;
            Ok(AsicColor::new(red, green, blue).into())
        }
    }
    else {
        if nb > 27 {
            Err(format!("{nb} is not a valid ink value for CPC"))
        }
        else {
            Ok(Ink::from(nb).into())
        }
    }
}

/// Reads one of the names of `values` as what it stands for.
fn one_of<T: Clone + Send + Sync + 'static, const N: usize>(
    values: [(&'static str, T); N]
) -> impl TypedValueParser<Value = T> {
    PossibleValuesParser::new(values.each_ref().map(|(name, _)| *name)).map(move |given| {
        values
            .iter()
            .find(|(name, _)| *name == given)
            .map(|(_, value)| value.clone())
            .expect("clap refuses the other names")
    })
}

fn mode_parser() -> impl TypedValueParser<Value = u8> {
    one_of([("0", 0), ("1", 1), ("2", 2)])
}

fn sprite_format_parser() -> impl TypedValueParser<Value = SpriteFormat> {
    one_of([
        ("linear", SpriteFormat(SpriteEncoding::Linear)),
        ("graycoded", SpriteFormat(SpriteEncoding::GrayCoded)),
        (
            "zigzag+graycoded",
            SpriteFormat(SpriteEncoding::ZigZagGrayCoded)
        )
    ])
}

fn parse_nb_colors(arg: &str) -> Result<u8, String> {
    match clap_parse_number(arg)? {
        nb @ 1..=16 => Ok(nb),
        nb => Err(format!("{nb} is not in 1..=16"))
    }
}

fn parse_sna_name(name: &str) -> Result<String, String> {
    if name.to_lowercase().ends_with("sna") {
        Ok(name.to_owned())
    }
    else {
        Err(format!("{name} has not a snapshot extension."))
    }
}

fn parse_dsk_name(name: &str) -> Result<String, String> {
    if name.to_lowercase().ends_with("dsk") {
        Ok(name.to_owned())
    }
    else {
        Err(format!("{name} has not a dsk extention."))
    }
}

fn parse_exec_name(name: &str) -> Result<Utf8PathBuf, String> {
    let fname = Utf8PathBuf::from(name);
    if let Some(ext) = fname.extension()
        && ext.len() > 3
    {
        return Err(format!("{ext} is not a valid amsdos extension."));
    }

    if let Some(stem) = fname.file_stem()
        && stem.len() > 8
    {
        return Err(format!("{stem} is not a valid amsdos file stem."));
    }

    Ok(fname)
}

/// The number of pens a palette argument can name: 0-15, plus 16 for the border.
pub const NB_PENS: usize = 17;

/// clap wants `&'static str` for names and flags, so the generated ones are
/// built once into a static table rather than leaked afresh on every call.
static PALETTE_ARG_NAMES: std::sync::LazyLock<Vec<[String; 4]>> = std::sync::LazyLock::new(|| {
    (0..NB_PENS)
        .map(|i| {
            [
                format!("PEN{i}"),
                format!("pen{i}"),
                format!("COLB{i}"),
                format!("colb{i}")
            ]
        })
        .collect()
});

/// `--penN <ink>` - one Gate Array ink for pen `N`.
fn pen_argument(index: usize) -> Arg {
    let [id, long, ..] = &PALETTE_ARG_NAMES[index];
    Arg::new(id.as_str())
        .long(long.as_str())
        .help(if index == 16 {
            "Ink number of the pen 16 (border)".to_owned()
        }
        else {
            format!("Ink number of the pen {index}")
        })
        .value_parser(clap_parse_number::<u8>)
}

/// `--colbN <colour>` - one ASIC colour for pen `N`, for the Amstrad Plus.
///
/// Accepts either spelling `AsicColor`'s own parser does: packed hex (`4A5`,
/// `0x4A5`) or `R,G,B` components (`4,10,5`).
fn colb_argument(index: usize) -> Arg {
    let [_, _, id, long] = &PALETTE_ARG_NAMES[index];
    Arg::new(id.as_str())
        .long(long.as_str())
        .help(format!(
            "Asic color for pen {index} (Amstrad Plus). Either packed hex \
             (4A5, 0x4A5) or R,G,B components 0-15 (4,10,5)"
        ))
        .value_parser(|raw: &str| raw.parse::<AsicColor>())
}

/// The group of all the `--penN` (`name` 0) or all the `--colbN` (`name` 2).
fn pens_group(id: &'static str, name: usize) -> ArgGroup {
    ArgGroup::new(id)
        .args(PALETTE_ARG_NAMES.iter().map(|names| names[name].as_str()))
        .multiple(true)
}

fn pens_values<T: Clone + Send + Sync + 'static>(
    matches: &ArgMatches,
    name: usize
) -> [Option<T>; NB_PENS] {
    std::array::from_fn(|i| {
        matches
            .get_one::<T>(PALETTE_ARG_NAMES[i][name].as_str())
            .cloned()
    })
}

/// The inks of `--pen0` to `--pen16`. Their arguments make the group `pen-inks`.
///
/// clap has no field for a numbered family of options: they are generated.
#[derive(Clone, Debug, Default)]
pub struct PenInks(pub [Option<u8>; NB_PENS]);

impl FromArgMatches for PenInks {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        Ok(Self(pens_values(matches, 0)))
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

impl Args for PenInks {
    fn augment_args(cmd: Command) -> Command {
        (0..NB_PENS)
            .fold(cmd, |cmd, i| cmd.arg(pen_argument(i)))
            .group(pens_group("pen-inks", 0))
    }

    fn augment_args_for_update(cmd: Command) -> Command {
        Self::augment_args(cmd)
    }
}

/// The colour of each pen, for one machine or the other: `--penN` (group
/// `pen-inks`) or `--colbN` (group `pen-colors`).
///
/// A palette is homogeneous: all Gate Array inks, or all ASIC colours.
/// There is no hardware that shows a mixture, so asking for one is a
/// mistake worth naming rather than resolving arbitrarily.
#[derive(Clone, Debug, Default)]
pub struct PenColors {
    pub inks: PenInks,
    pub colors: [Option<AsicColor>; NB_PENS]
}

impl FromArgMatches for PenColors {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        Ok(Self {
            inks: PenInks::from_arg_matches(matches)?,
            colors: pens_values(matches, 2)
        })
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

impl Args for PenColors {
    fn augment_args(cmd: Command) -> Command {
        (0..NB_PENS)
            .fold(cmd, |cmd, i| cmd.arg(pen_argument(i)).arg(colb_argument(i)))
            .group(pens_group("pen-inks", 0))
            .group(pens_group("pen-colors", 2).conflicts_with("pen-inks"))
    }

    fn augment_args_for_update(cmd: Command) -> Command {
        Self::augment_args(cmd)
    }
}

/// The palette the user asks for, on whichever machine they ask for.
#[derive(Args, Clone, Debug, Default)]
#[group(skip)]
pub struct PaletteArgs {
    /// OCP PAL file. The first palette among 12 is used
    // TODO specify a way to select any palette
    #[arg(
        long,
        alias = "ocp-pal",
        value_name = "OCP_PAL",
        value_parser = existing_utf8pathbuf_value_parser,
        conflicts_with_all = ["pen-inks", "pen-colors"]
    )]
    pub pal: Option<Utf8PathBuf>,

    /// GA PAL file. A binary file that contains the palette in Gate Array format
    #[arg(
        long,
        value_name = "GA_PAL",
        value_parser = existing_utf8pathbuf_value_parser,
        conflicts_with_all = ["pal", "pen-inks", "pen-colors"]
    )]
    pub ga_pal: Option<Utf8PathBuf>,

    /// Kit file for Amstrad Plus. A binary file that contains the 32 bytes
    #[arg(
        long,
        value_name = "KIT_PAL",
        value_parser = existing_utf8pathbuf_value_parser,
        conflicts_with_all = ["pal", "ga_pal", "pens", "unlock_pens", "pen-inks"]
    )]
    pub kit: Option<Utf8PathBuf>,

    /// Target the Amstrad Plus: build the palette out of 12-bit ASIC colours taken from the image, instead of the 27 Gate Array inks
    #[arg(long, conflicts_with_all = ["pal", "ga_pal", "pens", "kit", "pen-inks"])]
    pub plus: bool,

    /// Separated list of ink number. Use ',' as a separater
    #[arg(long, value_name = "PENS", conflicts_with_all = ["pal", "ga_pal", "pen-inks", "pen-colors"])]
    pub pens: Option<String>,

    #[command(flatten)]
    pub pen_colors: PenColors,

    /// When some pens are manually provided, allows to also use the other ones by automatically assign them missing inks. By default, this is forbidden.
    #[arg(long, conflicts_with_all = ["pal", "pens", "ga_pal"])]
    pub unlock_pens: bool
}

/// The files to write the palette of the result in. Each option names a format.
#[derive(Args, Clone, Debug, Default)]
#[group(skip)]
pub struct ExportPaletteArgs {
    /// Name of the binary file that contains the palette (Gate Array format)
    // TODO really save a OCP palette and create an additional Gate array export in order to be constant with loading
    #[arg(short, long, value_name = "EXPORT_PALETTE")]
    pub palette: Option<Utf8PathBuf>,

    /// Name of the binary file that contains the palette in Amstrad Plus kit format (32 bytes)
    #[arg(long, value_name = "EXPORT_KIT")]
    pub kit: Option<Utf8PathBuf>,

    /// Name of the binary file that will contain the ink numbers (usefull for system based color change)
    #[arg(short, long, value_name = "EXPORT_INKS")]
    pub inks: Option<Utf8PathBuf>,

    /// Name of the file that will contain all the steps for a fade out transition (Gate Array format)
    #[arg(long = "palette_fadeout", value_name = "EXPORT_PALETTE_FADEOUT")]
    pub palette_fadeout: Option<Utf8PathBuf>,

    /// Name of the file that will contain all the steps for a fade out transition
    #[arg(long = "ink_fadeout", value_name = "EXPORT_INK_FADEOUT")]
    pub ink_fadeout: Option<Utf8PathBuf>
}

/// Simple CPC image conversion tool
#[derive(Parser, Clone, Debug)]
#[command(
    name = "CPC image conversion tool",
    author = "Krusty/Benediction",
    version = built_info::PKG_VERSION
)]
pub struct Img2CpcArgs {
    /// Filename to convert
    #[arg(value_name = "SOURCE", value_parser = existing_utf8pathbuf_value_parser)]
    pub source: Utf8PathBuf,

    /// Screen mode of the image to convert.
    #[arg(short, long, value_name = "MODE", default_value = "0", value_parser = mode_parser())]
    pub mode: u8,

    /// Pen to use when the byte is too small
    #[arg(long, value_name = "MISSING_PEN", value_parser = clap_parse_number::<u8>)]
    pub missing_pen: Option<u8>,

    /// Crop the picture if it is too large according  to the destination
    #[arg(long = "crop")]
    pub crop_if_too_large: bool,

    /// Specify a full screen displayed using 2 non consecutive banks.
    #[arg(long, conflicts_with = "overscan")]
    pub fullscreen: bool,

    /// Specify an overscan screen (crtc meaning).
    #[arg(long)]
    pub overscan: bool,

    /// Specify a standard screen manipulation.
    #[arg(long, conflicts_with_all = ["overscan", "fullscreen"])]
    pub standard: bool,

    /// Skip odd pixels when reading the image (usefull when the picture is mode 0 with duplicated pixels
    #[arg(short, long = "skipoddpixels")]
    pub skip_odd_pixels: bool,

    /// Number of pixel columns to skip on the left.
    #[arg(long = "columnstart", value_name = "PIXEL_COLUMN_START", value_parser = clap_parse_number::<u32>)]
    pub column_start: Option<u32>,

    /// Number of pixel columns to keep.
    #[arg(long = "columnskept", value_name = "PIXEL_COLUMNS_KEPT", value_parser = clap_parse_number::<u32>)]
    pub columns_kept: Option<u32>,

    /// Number of pixel lines to skip.
    #[arg(long = "linestart", value_name = "PIXEL_LINE_START", value_parser = clap_parse_number::<u32>)]
    pub line_start: Option<u32>,

    /// Number of pixel lines to keep.
    #[arg(long = "lineskept", value_name = "PIXEL_LINES_KEPT", value_parser = clap_parse_number::<u32>)]
    pub lines_kept: Option<u32>,

    /// Enable true-color conversion (resize + automatic palette selection if none is given) and dither into the target palette with this algorithm, instead of the default exact-transfer behaviour.
    #[arg(
        long,
        value_name = "DITHER",
        value_parser = one_of([
            ("ordered", DitherAlgorithm::OrderedArbitrary),
            ("floyd-steinberg", DitherAlgorithm::FloydSteinberg),
            ("false-floyd-steinberg", DitherAlgorithm::FalseFloydSteinberg),
            ("jarvis-judice-ninke", DitherAlgorithm::JarvisJudiceNinke),
            ("stucki", DitherAlgorithm::Stucki),
            ("atkinson", DitherAlgorithm::Atkinson),
            ("burkes", DitherAlgorithm::Burkes),
            ("sierra-3", DitherAlgorithm::Sierra3),
            ("sierra-2", DitherAlgorithm::Sierra2),
            ("sierra-lite", DitherAlgorithm::SierraLite)
        ])
    )]
    pub dither: Option<DitherAlgorithm>,

    /// Enable true-color conversion and use this resampling filter when resizing to the target resolution. Defaults to lanczos3 once true-color conversion is enabled.
    #[arg(
        long,
        value_name = "RESIZE_FILTER",
        value_parser = one_of([
            ("nearest", ResizeFilter::Nearest),
            ("triangle", ResizeFilter::Triangle),
            ("catmullrom", ResizeFilter::CatmullRom),
            ("gaussian", ResizeFilter::Gaussian),
            ("lanczos3", ResizeFilter::Lanczos3)
        ])
    )]
    pub resize_filter: Option<ResizeFilter>,

    /// Enable true-color conversion and cap automatic palette selection to this many colors (still bounded by the mode's own budget). Has no effect on pens already pinned by --penN without --unlock-pens.
    #[arg(long, value_name = "COLORS", value_parser = parse_nb_colors)]
    pub colors: Option<u8>,

    /// Enable true-color conversion and bias automatic palette selection away from fully-saturated inks when a less colorful hardware match would do almost as well. The Gate Array has only 3 truly neutral inks (black, medium grey, white), so an unbiased selection can otherwise waste most of a grayscale or pastel photo's color budget on saturated substitutes once those three are taken. Not a strict improvement for a vividly colorful source, where it can fit some hues less precisely - hence opt-in.
    #[arg(long)]
    pub prefer_neutral_palette: bool,

    /// Enable true-color conversion and bias automatic palette selection toward colors that stand out from the image's own dominant tone, even if they cover very few pixels. Plain frequency-weighted selection can otherwise spend the whole color budget on a large uniform area (a night sky) and let a small but visually critical accent (its stars) get diluted away entirely. Not a strict improvement for a source with no real outlier colors, where it does nothing useful - hence opt-in.
    #[arg(long)]
    pub prefer_salient_palette: bool,

    /// Enable true-color conversion and choose the strategy automatic palette selection uses to fill whatever pens aren't already pinned. 'kmeans' (default): weighted k-means clustering, fast regardless of how big the hardware's native color space is. 'greedy': exhaustive forward selection - at each remaining slot, tries every representable hardware color and keeps whichever single one most reduces total error, so it directly optimizes the real objective at each step (and, as a side effect, tends to keep a rare-but-important accent color without needing --prefer-salient-palette at all) rather than approximating it through clustering. Much more expensive for --plus (4096 native colors to try at every step) than for the Gate Array (27).
    #[arg(
        long,
        value_name = "PALETTE_ALGORITHM",
        value_parser = one_of([
            ("kmeans", PaletteAlgorithm::KMeans),
            ("greedy", PaletteAlgorithm::Greedy)
        ])
    )]
    pub palette_algorithm: Option<PaletteAlgorithm>,

    /// With --dither ordered, relax the ordered dither's usual rule against mixing very different hues in proportion to local detail in the source image: suppressed in flat regions (where it would look like colored speckle), relaxed near real edges and fine lines (where the same color mismatch can help represent genuine sub-pixel anti-aliasing). A deliberate trade-off, not a strict improvement - can reintroduce a little color fringing at edges - so opt-in and ignored by every dither algorithm other than ordered.
    #[arg(long)]
    pub dither_edge_aware: bool,

    #[command(flatten)]
    pub palette: PaletteArgs,

    #[command(subcommand)]
    pub command: Option<Img2CpcCommand>
}

#[derive(Subcommand, Clone, Debug)]
pub enum Img2CpcCommand {
    /// Generate a snapshot with the converted image.
    Sna {
        /// snapshot filename to generate
        #[arg(value_name = "SNA", value_parser = parse_sna_name)]
        fname: String
    },
    /// Generate a DSK with an executable of the converted image.
    Dsk {
        /// dsk filename to generate
        #[arg(value_name = "DSK", value_parser = parse_dsk_name)]
        fname: String
    },
    /// Generate an OCP SCR file
    Scr(ScrArgs),
    /// Generate a binary file to manually copy in a DSK or M4 folder.
    Exec {
        /// executable to generate
        #[arg(value_name = "FILENAME", value_parser = parse_exec_name)]
        fname: Utf8PathBuf
    },
    /// Generate a sprite file to be included inside an application
    Sprite(SpriteArgs),
    /// Generate a list of sprites
    Tile(TileArgs),
    /// Directly send the code on the M4 through a snapshot
    #[cfg(feature = "xferlib")]
    M4 {
        /// Address of the M4
        #[arg(value_name = "CPCM4")]
        address: String,

        /// Monitor the source file modification and restart the conversion and transfer automatically. Picture must ALWAYS be valid.
        #[cfg(feature = "watch")]
        #[arg(long)]
        watch: bool
    }
}

#[derive(Args, Clone, Debug)]
#[group(skip)]
pub struct ScrArgs {
    /// Request a compressed screen
    #[arg(short, long)]
    pub compress: bool,

    /// Screen width in number of chars
    #[arg(
        long,
        aliases = ["horizontal-displayed-character-number", "width", "R1"],
        value_name = "R1",
        value_parser = clap_parse_number::<u8>
    )]
    pub r1: Option<u8>,

    /// Screen height in number of chars
    #[arg(
        long,
        aliases = ["vertical-displayed-character-number", "height"],
        value_name = "R6",
        value_parser = clap_parse_number::<u8>
    )]
    pub r6: Option<u8>,

    /// Filename to generate
    #[arg(short, long, value_name = "SCR")]
    pub output: String,

    #[command(flatten)]
    pub export: ExportPaletteArgs
}

/// The size to resize the picture to. Each option enables the true-color conversion.
#[derive(Args, Clone, Copy, Debug)]
#[group(skip)]
pub struct OutSizeArgs {
    /// Enable true-color conversion (see --dither/--resize-filter/--colors) and resize the source image to this pixel width first. Defaults to the source image's own width.
    #[arg(long, value_name = "OUT_WIDTH", value_parser = clap_parse_number::<u32>)]
    pub out_width: Option<u32>,

    /// Enable true-color conversion (see --dither/--resize-filter/--colors) and resize the source image to this pixel height first. Defaults to the source image's own height.
    #[arg(long, value_name = "OUT_HEIGHT", value_parser = clap_parse_number::<u32>)]
    pub out_height: Option<u32>
}

/// The encoding of the sprites.
#[derive(Clone, Copy)]
pub struct SpriteFormat(pub SpriteEncoding);

impl std::fmt::Debug for SpriteFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.0 {
            SpriteEncoding::Linear => "linear",
            SpriteEncoding::GrayCoded => "graycoded",
            SpriteEncoding::LeftToRightToLeft => "zigzag",
            SpriteEncoding::ZigZagGrayCoded => "zigzag+graycoded"
        })
    }
}

/// The code that displays a sprite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpriteCodeKind {
    Masked,
    BackupAndMasked
}

#[derive(Args, Clone, Debug)]
#[group(skip)]
pub struct SpriteArgs {
    /// Name of the assembly file that contains the size of the sprite
    #[arg(short, long, value_name = "CONFIGURATION")]
    pub configuration: Option<String>,

    #[arg(short, long, value_name = "FORMAT", default_value = "linear", value_parser = sprite_format_parser())]
    pub format: SpriteFormat,

    /// Filename where the sprite is stored
    #[arg(
        short,
        long,
        value_name = "SPRITE_FNAME",
        required_unless_present = "code"
    )]
    pub output: Option<String>,

    /// Screen width in number of chars
    #[arg(
        long,
        aliases = ["horizontal-displayed-character-number", "width", "R1"],
        value_name = "R1",
        value_parser = clap_parse_number::<u8>,
        requires = "code"
    )]
    pub r1: Option<u8>,

    /// Filename where to store the Z80 display code
    #[arg(
        long,
        value_name = "SPRITE_ASM",
        required_unless_present = "output",
        requires = "mask_color",
        requires = "replacement_color"
    )]
    pub code: Option<String>,

    /// The kind of code to generate
    #[arg(
        long,
        value_name = "SPRITE_ASM_KIND",
        requires = "code",
        default_value = "masked",
        value_parser = one_of([
            ("masked", SpriteCodeKind::Masked),
            ("backup+masked", SpriteCodeKind::BackupAndMasked)
        ])
    )]
    pub kind: SpriteCodeKind,

    /// Label for the generated asm code
    #[arg(short, long, value_name = "SPRITE_ASM_LABEL")]
    pub label: Option<String>,

    /// Filename where the mask is stored
    #[arg(
        short,
        long,
        value_name = "MASK_FNAME",
        requires = "mask_color",
        requires = "replacement_color"
    )]
    pub mask: Option<String>,

    /// Color that represents the mask in the input image (ink for Amstrad CPC, hexcolor for Amstrad Plus)
    #[arg(long, alias = "mask-ink", value_name = "MASK_COLOR", value_parser = clap_parse_ink_or_color)]
    pub mask_color: Option<AnyColor>,

    /// Color that replaces the mask color in the sprite data (ink for Amstrad CPC, hexcolor for Amstrad Plus)
    #[arg(
        long,
        alias = "replacement-ink",
        value_name = "REPLACEMENT_COLOR",
        value_parser = clap_parse_ink_or_color
    )]
    pub replacement_color: Option<AnyColor>,

    #[command(flatten)]
    pub out_size: OutSizeArgs,

    #[command(flatten)]
    pub export: ExportPaletteArgs
}

#[derive(Args, Clone, Debug)]
#[group(skip)]
pub struct TileArgs {
    /// Width (in bytes) of a tile
    #[arg(short = 'W', long, value_name = "WIDTH", value_parser = clap_parse_number::<usize>)]
    pub width: usize,

    /// Height (in lines) of a tile
    #[arg(short = 'H', long, value_name = "HEIGHT", value_parser = clap_parse_number::<usize>)]
    pub height: usize,

    /// Horizontal number of tiles to extract. Extra tiles are ignored
    #[arg(long = "horiz_count", value_name = "HORIZ_COUNT", value_parser = clap_parse_number::<usize>)]
    pub horiz_count: Option<usize>,

    /// Vertical number of tiles to extract. Extra tiles are ignored
    #[arg(long = "vert_count", value_name = "VERT_COUNT", value_parser = clap_parse_number::<usize>)]
    pub vert_count: Option<usize>,

    /// Name of the assembly file that contains the size of the sprite
    #[arg(short, long, value_name = "CONFIGURATION")]
    pub configuration: Option<String>,

    #[arg(short, long, value_name = "FORMAT", default_value = "linear", value_parser = sprite_format_parser())]
    pub format: SpriteFormat,

    /// Filename to generate. Will be postfixed by the number
    #[arg(short, long, value_name = "SPRITE_FNAME")]
    pub output: String,

    #[command(flatten)]
    pub out_size: OutSizeArgs,

    #[command(flatten)]
    pub export: ExportPaletteArgs
}

/// Build the clap Command for img2cpc
pub fn build_img2cpc_args_parser() -> Command {
    Img2CpcArgs::command()
}

/// Generate PNG from CPC files
#[derive(Parser, Clone, Debug)]
#[command(name = "cpc2png")]
pub struct Cpc2ImgArgs {
    /// Screen mode of the image to convert.
    #[arg(short, long, value_name = "MODE", default_value = "0", value_parser = mode_parser())]
    pub mode: u8,

    /// Horizontally double the pixels
    #[arg(long = "mode0ratio")]
    pub mode0ratio: bool,

    /// File to Read. Can be a .scr, a .pal
    #[arg(value_name = "INPUT")]
    pub input: Utf8PathBuf,

    /// Image to generate
    #[arg(value_name = "OUTPUT")]
    pub output: Utf8PathBuf,

    #[command(flatten)]
    pub palette: PaletteArgs,

    #[command(subcommand)]
    pub command: Option<Cpc2ImgCommand>
}

#[derive(Subcommand, Clone, Copy, Debug)]
pub enum Cpc2ImgCommand {
    /// Load an ocp palette file
    Palette,
    /// Load from a linear sprite data
    Sprite {
        /// Width of the sprite in pixels
        #[arg(long, value_name = "WIDTH", value_parser = clap_parse_number::<usize>)]
        width: usize
    },
    /// Load from a 16kb screen data
    Screen {
        /// Width of the screen in bytes
        #[arg(long, value_name = "WIDTH", default_value = "80", value_parser = clap_parse_number::<usize>)]
        width: usize
    }
}

/// Build the clap Command for cpc2img
pub fn build_cpc2img_args_parser() -> Command {
    Cpc2ImgArgs::command()
}

/// Palette specification for the fade command (no unlock-pens option).
#[derive(Args, Clone, Debug)]
#[group(skip)]
pub struct FadePaletteArgs {
    /// OCP PAL file. The first palette among 12 is used
    #[arg(long, value_parser = existing_utf8pathbuf_value_parser, conflicts_with = "pen-inks")]
    pub pal: Option<Utf8PathBuf>,

    /// Separated list of ink numbers. Use ',' as separator
    #[arg(long, conflicts_with_all = ["pal", "pen-inks"])]
    pub pens: Option<String>,

    #[command(flatten)]
    pub inks: PenInks
}

#[cfg(test)]
mod tests {
    use super::*;

    const PICTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/plus_sprite.png");

    fn img2cpc(options: &[&str], command: &[&str]) -> Result<Img2CpcArgs, String> {
        let line = [&["img2cpc"], options, &[PICTURE], command].concat();
        Img2CpcArgs::try_parse_from(line).map_err(|e| e.to_string())
    }

    #[test]
    fn the_command_lines_are_sound() {
        build_img2cpc_args_parser().debug_assert();
        build_cpc2img_args_parser().debug_assert();
        crate::fade_build_args().debug_assert();
    }

    #[test]
    fn a_palette_is_for_one_machine() {
        let args = img2cpc(&["--pen0", "26", "--pen16", "0x1"], &[]).unwrap();
        let inks = args.palette.pen_colors.inks.0;
        assert_eq!((inks[0], inks[1], inks[16]), (Some(26), None, Some(1)));

        let args = img2cpc(&["--colb3", "4,10,5", "--plus"], &[]).unwrap();
        assert_eq!(
            args.palette.pen_colors.colors[3],
            Some(AsicColor::new(4, 10, 5))
        );

        for refused in [
            ["--pen0", "1", "--colb1", "4A5"],
            ["--pen0", "1", "--pens", "1,2"],
            ["--pens", "1,2", "--colb16", "4A5"],
            ["--pal", PICTURE, "--pen16", "1"],
            ["--kit", PICTURE, "--ga-pal", PICTURE]
        ] {
            assert!(img2cpc(&refused, &[]).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn a_color_is_an_ink_or_has_a_prefix() {
        let ink = |nb: u8| Ok(AnyColor::from(Ink::from(nb)));
        assert_eq!(clap_parse_ink_or_color("0"), ink(0));
        assert_eq!(clap_parse_ink_or_color("26"), ink(26));
        assert_eq!(
            clap_parse_ink_or_color("0x4A5"),
            Ok(AsicColor::new(4, 10, 5).into())
        );
        assert!(clap_parse_ink_or_color("28").is_err());
        assert!(clap_parse_ink_or_color("#1000").is_err());
    }

    #[test]
    fn flags_want_no_value() {
        match img2cpc(&[], &["scr", "-c", "-o", "a.scr"]).unwrap().command {
            Some(Img2CpcCommand::Scr(scr)) => assert!(scr.compress),
            other => panic!("{other:?}")
        }
        #[cfg(feature = "watch")]
        match img2cpc(&[], &["m4", "--watch", "cpc"]).unwrap().command {
            Some(Img2CpcCommand::M4 { watch, .. }) => assert!(watch),
            other => panic!("{other:?}")
        }
    }

    #[test]
    fn names_are_what_they_stand_for() {
        let args = img2cpc(
            &["--dither", "sierra-lite", "-m", "2"],
            &["sprite", "-o", "a", "-f", "graycoded"]
        )
        .unwrap();
        assert_eq!(args.dither, Some(DitherAlgorithm::SierraLite));
        assert_eq!(args.mode, 2);
        match args.command {
            Some(Img2CpcCommand::Sprite(sprite)) => {
                assert_eq!(format!("{:?}", sprite.format), "graycoded");
                assert_eq!(sprite.kind, SpriteCodeKind::Masked);
            },
            other => panic!("{other:?}")
        }
        assert!(img2cpc(&["--dither", "none"], &[]).is_err());
        assert!(img2cpc(&["--colors", "17"], &[]).is_err());
        assert!(img2cpc(&["-m", "3"], &[]).is_err());
    }
}
