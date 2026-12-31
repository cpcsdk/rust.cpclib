use std::io::Write;

use anyhow::{self, Error};
use camino_tempfile as tempfile;
use clap::Command;
use cpclib::asm::preamble::defb_elements;
use cpclib::asm::{ListingExt, assemble, assemble_to_amsdos_file};
use cpclib::common::camino::{Utf8Path, Utf8PathBuf};
use cpclib::common::clap;
use cpclib::common::event::EventObserver;
use cpclib::common::itertools::Itertools;
use cpclib::common::winnow::{BStr, Parser};
use cpclib::disc::AmsdosDisc as _;
use cpclib::disc::amsdos::*;
use cpclib::disc::disc::Disc;
use cpclib::disc::edsk::Head;
use cpclib::image::image::Mode;
use cpclib::image::transfer::*;

// Most of this tool is Gate Array work: 27 inks, written through the GA ports.
// The Plus path is a *choice made at the command line* and travels as an
// `AnyLockablePalette`, so it is spelled out where it matters rather than
// making every signature here generic.
type PaletteInk = cpclib::image::ga::Palette<Ink>;
type LockablePalette = cpclib::image::ga::LockablePalette<Ink>;
type ColorMatrix = cpclib::image::image::ColorMatrix<Ink>;
type AsicPalette = cpclib::image::ga::Palette<AsicColor>;
type AsicLockablePalette = cpclib::image::ga::LockablePalette<AsicColor>;
use cpclib::image::asic::AsicColor;
use cpclib::image::color::AmstradColor;
use cpclib::image::ga::{AnyLockablePalette, AnyPalette};
use cpclib::image::kit::Kit;
use cpclib::image::ocp::{self, OcpPalette};
use cpclib::sna::*;
#[cfg(feature = "xferlib")]
use cpclib::xfer::CpcXfer;
use cpclib::{ExtendedDsk, Ink, Palette, Pen, sna};
use cpclib_image::color::AnyColor;
use fs_err::File;
#[cfg(feature = "watch")]
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use owo_colors::{DynColors, OwoColorize};

pub mod cmdline;

pub use cmdline::*;

pub mod built_info {
    include!(concat!(env!("OUT_DIR"), "/built.rs"));
}

fn any_color_to_amstrad_color<C>(color: AnyColor) -> Result<C, String>
where C: AmstradColor + std::convert::TryFrom<AnyColor, Error = String> {
    match color {
        AnyColor::GateArray(ink) if C::is_plus() => Ok(C::from(ink)),
        color => C::try_from(color)
    }
}

/// The palette the user asked for, on whichever machine they asked for.
///
/// `--kit`/`--colbN` mean the Amstrad Plus and give the `Asic` variant; every
/// other spelling means the Gate Array and behaves exactly as it always has.
pub fn get_requested_palette(args: &PaletteArgs) -> Result<AnyLockablePalette, AmsdosError> {
    if let Some(fname) = &args.kit {
        let kit = Kit::from_file(fname)
            .map_err(|e| AmsdosError::IO(format!("Unable to read the kit palette file: {e}")))?;
        return Ok(AsicLockablePalette::unlocked(AsicPalette::from(kit)).into());
    }

    // An ASIC palette, either named colour by colour or left to the converter.
    // `--colbN` conflicts with every `--penN`, so seeing one here means the
    // whole palette is ASIC.
    let colors = &args.pen_colors.colors;
    let named_colors = colors.iter().any(Option::is_some);
    if named_colors || args.plus {
        let mut palette = AsicPalette::empty();
        for (i, color) in colors.iter().enumerate() {
            if let Some(color) = color {
                palette.set(i as i32, *color);
            }
        }
        // Same rule as the Gate Array path: naming some colours pins the
        // palette unless the user explicitly allows the rest to be chosen.
        return Ok(if named_colors && !args.unlock_pens {
            AsicLockablePalette::locked(palette)
        }
        else {
            AsicLockablePalette::unlocked(palette)
        }
        .into());
    }

    if let Some(fname) = &args.ga_pal {
        let pal = PaletteInk::from_iter(fs_err::read(fname)?);
        return Ok(LockablePalette::unlocked(pal).into());
    }

    Ok(requested_inks(
        args.pens.as_deref(),
        args.pal.as_deref(),
        &args.pen_colors.inks,
        args.unlock_pens
    )?
    .into())
}

/// The Gate Array palette given by a list of inks (`--pens`), an OCP file
/// (`--pal`) or ink by ink (`--penN`).
fn requested_inks(
    pens: Option<&str>,
    ocp_pal: Option<&Utf8Path>,
    inks: &PenInks,
    unlock_pens: bool
) -> Result<LockablePalette, AmsdosError> {
    if let Some(pens) = pens {
        let numbers = pens
            .split(',')
            .map(|ink| {
                cpclib::common::parse_value::<_, ()>
                    .parse(BStr::new(ink))
                    .unwrap_or_else(|_| Ink::from(ink.replace("GA_", "")).gate_array_value() as _)
            })
            .map(|n: u32| Ink::from(n))
            .collect::<Vec<_>>();
        Ok(LockablePalette::unlocked(numbers.into()))
    }
    else if let Some(fname) = ocp_pal {
        let (mut data, _header) = cpclib::disc::read(fname)?; // get the file content but skip the header
        let data = data.make_contiguous();
        let pal = OcpPalette::from_buffer(data)?;
        Ok(LockablePalette::unlocked(pal.palette(0).clone()))
    }
    else {
        let mut one_pen_set = false;
        let mut palette = PaletteInk::empty();
        for (i, ink) in inks.0.iter().enumerate().take(16) {
            if let Some(ink) = ink {
                one_pen_set = true;
                palette.set(i as i32, *ink);
            }
        }
        if unlock_pens || !one_pen_set {
            Ok(LockablePalette::unlocked(palette))
        }
        else {
            Ok(LockablePalette::locked(palette))
        }
    }
}

/// Write out whatever palette exports the user asked for.
///
/// Each flag names a format, not a machine: `--palette` writes the 17 Gate
/// Array bytes and `--kit` the Plus's 32. A Gate Array palette can be written
/// either way - the 27 inks are a subset of the ASIC's colours - but an
/// Amstrad Plus palette has no Gate Array spelling, so `--palette` says so and
/// points at `--kit`.
///
/// The remaining exports (`--inks`, the two fade-outs) are Gate Array notions -
/// an ink *number*, and a walk down the 27-ink ladder - and say the same.
fn export_palette(args: &ExportPaletteArgs, any: &AnyPalette) -> anyhow::Result<()> {
    if let Some(palette_fname) = &args.palette {
        let palette = any.gate_array().ok_or_else(|| {
            anyhow::anyhow!(
                "--palette exports the Gate Array format, which cannot hold the 12-bit \
                 colours of an Amstrad Plus palette. Use --kit to export its 32 bytes."
            )
        })?;
        let bytes: Vec<u8> = palette.into();
        fs_err::write(palette_fname, bytes)?;
    }

    if let Some(kit_fname) = &args.kit {
        // A Gate Array palette is exportable as a kit: every ink has an
        // exact ASIC colour. The reverse is what is impossible.
        let bytes = match any {
            AnyPalette::Asic(_) => any.asic_bytes().unwrap(),
            AnyPalette::GateArray(p) => {
                AnyPalette::Asic(AsicPalette::from(p.clone()))
                    .asic_bytes()
                    .unwrap()
            },
        };
        fs_err::write(kit_fname, bytes)?;
    }

    let gate_array = |option: &str| {
        any.gate_array().ok_or_else(|| {
            anyhow::anyhow!(
                "{option} exports ink numbers, which only exist on the Gate Array - this is an \
                 Amstrad Plus palette. Use --kit to export its 32 bytes instead."
            )
        })
    };

    if let Some(fade_fname) = &args.palette_fadeout {
        let palettes = gate_array("--palette_fadeout")?.rgb_fadout();
        let bytes = palettes
            .iter()
            .flat_map(|x| x.to_gate_array_with_default(0.into()))
            .collect_vec();
        assert_eq!(palettes.len() * 17, bytes.len());
        fs_err::write(fade_fname, bytes)?;
    }

    let numbers = |palette: &PaletteInk| palette.inks().iter().map(|i| i.number()).collect_vec();

    if let Some(inks_fname) = &args.inks {
        fs_err::write(inks_fname, numbers(gate_array("--inks")?))?;
    }

    if let Some(fade_fname) = &args.ink_fadeout {
        let palettes = gate_array("--ink_fadeout")?.rgb_fadout();
        fs_err::write(fade_fname, palettes.iter().flat_map(numbers).collect_vec())?;
    }

    Ok(())
}

/// The palette installation as a single self-contained block.
///
/// `palette_installation_code` keeps its data separate so a display routine can
/// place it past its own final `jp`. A loader has no such tail, so the bytes go
/// inline and the code jumps over them.
fn palette_installation_inline(pal: &AnyPalette) -> String {
    let (code, data) = palette_installation_code(pal);
    if data.is_empty() {
        code
    }
    else {
        format!("{code}\n\tjr palette_installed\n{data}\npalette_installed\n")
    }
}

fn standard_linked_code(mode: u8, pal: &AnyPalette, screen: &[u8]) -> String {
    let base_code = standard_display_code(mode, pal);
    format!(
        "   org 0x1000
        di
        ld sp, $

        ; Copy image on screen
        ld hl, image
        ld de, 0xc000
        ld bc, image_end - image
        call lz4_uncrunch

        ; Copy visualization code
        ld hl, code
        ld de, 0x4000
        ld bc, code_end - code
        ldir

        ei
        jp 0x4000
lz4_uncrunch
    {decompressor}
code
    {code}
code_end
        assert $ < 0x4000
image
    {screen}
image_end

        assert $<0xc000
    ",
        decompressor = include_str!("lz4_docent.asm"),
        code = defb_elements(&assemble(&base_code).unwrap()),
        screen = defb_elements(screen)
    )
}

// Produce the code that display a standard screen
//
// It installs the palette itself rather than leaving it to the caller: a
// snapshot's `GA_PAL` registers can carry 27 Gate Array inks and nothing else,
// so an Amstrad Plus palette has no other way in.
fn standard_display_code(mode: u8, palette: &AnyPalette) -> String {
    let code_mode = match mode {
        0 => 0x8C,
        1 => 0x8D,
        2 => 0x8E,
        _ => unreachable!()
    };
    let palette_code = palette_installation_inline(palette);

    format!(
        "
        org 0x1000
        di

        BREAKPOINT
    

        {palette_code}

        ld bc, 0x7f00 + 0x{code_mode:x}
        out (c), c

        jp $
    "
    )
}

/// The palette installation, and the data it needs after the routine.
///
/// The Gate Array writes 16 inks through port `0x7f00`, one `out` per pen. The
/// Plus cannot: its colours are 12-bit, so the ASIC is unlocked, the 32 bytes
/// are `ldir`ed into the colour registers at `0x6400`, and the ASIC is locked
/// again. The bytes are data - they are emitted *after* the routine's final
/// `jp`, never in its path.
fn palette_installation_code(palette: &AnyPalette) -> (String, String) {
    match palette {
        AnyPalette::GateArray(_) => {
            let inks = palette
                .gate_array_bytes()
                .expect("a Gate Array palette must produce its ink values");
            let mut code = String::from("\tld bc, 0x7f00\n");
            for ink in inks.iter().take(16) {
                code += &format!("\tld a, {ink}\n\t out (c), c\n\tout (c), a\n\t inc c\n");
            }
            (code, String::new())
        },
        AnyPalette::Asic(_) => {
            let bytes = palette
                .asic_bytes()
                .expect("an ASIC palette must produce its 32 bytes");
            (
                "
            LD         HL,tasic
            LD         D,17
delock      LD         BC,#BC00
            LD         A,(HL)
            OUT        (C),A
            INC        HL
            DEC        D
            JP         NZ,delock 
            jp continue 

tasic       DB         255,0,255,119,179,81,168,212,98,57,156,70,43,21,138,205,238
        
        continue

        ld bc, 0x7fb8 ; connect the ASIC
        out (c), c
        ld hl, palette_tab
        ld de, 0x6400
        ld bc, 32
        ldir
        ld bc, 0x7fa0 ; lock it again
        out (c), c
"
                .to_owned(),
                format!("\npalette_tab\n\t{}\n", defb_elements(&bytes))
            )
        }
    }
}

fn fullscreen_display_code(mode: u8, crtc_width: usize, palette: &AnyPalette) -> String {
    let code_mode = match mode {
        0 => 0x8C,
        1 => 0x8D,
        2 => 0x8E,
        _ => unreachable!()
    };

    let r12 = 0x20 + 0b0000_1100;

    let (palette_code, palette_data) = palette_installation_code(palette);

    format!(
        "
        org 0x1000

        BREAKPOINT

        di
        ld hl, 0xc9fb
        ld (0x38), hl
        ld sp, $
        ei

        ld bc, 0x7f00 + 0x{code_mode:x}
        out (c), c

        ld bc, 0xbc00 + 1
        out (c), c
        ld bc, 0xbd00 + {crtc_width}
        out (c), c

        ld bc, 0xbc00 + 2
        out (c), c
        ld bc, 0xbd00 + 50
        out (c), c

        ld bc, 0xbc00 + 12
        out (c), c
        ld bc, 0xbd00 + {r12}
        out (c), c

        ld bc, 0xbc00 + 13
        out (c), c
        ld bc, 0xbd00 + 0x00
        out (c), c

        ld bc, 0xbc00 + 7
        out (c), c
        ld bc, 0xbd00 + 35
        out (c), c

        ld bc, 0xbc00 + 6
        out (c), c
        ld bc, 0xbd00 + 38
        out (c), c

        {palette_code}

frame_loop
        ld b, 0xf5
vsync_loop
        in a, (c)
        rra
        jr nc, vsync_loop




        jp frame_loop
{palette_data}
    "
    )
}

fn get_output_format<C>(args: &Img2CpcArgs) -> Result<OutputFormat<C>, String>
where C: AmstradColor + std::convert::TryFrom<AnyColor, Error = String> {
    let format = match &args.command {
        Some(Img2CpcCommand::Sprite(sprite)) => {
            let sprite_format = sprite.format.0;

            // eventually handle sprite masking (the code to display it needs the mask too)
            if sprite.mask.is_some() || sprite.code.is_some() {
                let color = |color: &Option<AnyColor>| {
                    any_color_to_amstrad_color::<C>(
                        color.clone().expect("clap wants the colors of the mask")
                    )
                };
                OutputFormat::MaskedSprite {
                    sprite_format,
                    mask_ink: color(&sprite.mask_color)?,
                    replacement_ink: color(&sprite.replacement_color)?
                }
            }
            else {
                OutputFormat::Sprite(sprite_format)
            }
        },
        Some(Img2CpcCommand::Tile(tile)) => {
            OutputFormat::TileEncoded {
                tile_width: TileWidthCapture::NbBytes(tile.width),
                tile_height: TileHeightCapture::NbLines(tile.height),

                horizontal_movement: TileHorizontalCapture::AlwaysFromLeftToRight,
                vertical_movement: TileVerticalCapture::AlwaysFromTopToBottom,

                grid_width: tile
                    .horiz_count
                    .map_or(GridWidthCapture::FullWidth, GridWidthCapture::TilesInRow),
                grid_height: tile.vert_count.map_or(
                    GridHeightCapture::FullHeight,
                    GridHeightCapture::TilesInColumn
                )
            }
        },
        _ if args.overscan || args.fullscreen => {
            OutputFormat::CPCMemory {
                output_dimension: CPCScreenDimension::overscan(),
                display_address: DisplayCRTCAddress::new_overscan_from_page(2)
            }
        },
        command => {
            // assume it is a standard screen
            let mut format = CPCScreenDimension::standard();
            if let Some(Img2CpcCommand::Scr(scr)) = command {
                if let Some(r1) = scr.r1 {
                    format.horizontal_displayed = r1;
                }
                if let Some(r6) = scr.r6 {
                    format.vertical_displayed = r6;
                }
            }
            OutputFormat::CPCMemory {
                output_dimension: format,
                display_address: DisplayCRTCAddress::new_standard_from_page(3)
            }
        }
    };
    Ok(format)
}

// TODO - Add the ability to import a target palette
#[allow(clippy::cast_possible_wrap)]
#[allow(clippy::cast_possible_truncation)]
/// The whole conversion is monomorphised on the colour type: the machine is
/// decided once, here, from the palette the user asked for, and nothing
/// downstream has to keep asking.
fn convert(args: &Img2CpcArgs, o: &dyn EventObserver) -> anyhow::Result<()> {
    match get_requested_palette(&args.palette)? {
        AnyLockablePalette::GateArray(palette) => convert_with_palette(args, palette, o),
        AnyLockablePalette::Asic(palette) => convert_with_palette(args, palette, o)
    }
}

fn convert_with_palette<C>(
    args: &Img2CpcArgs,
    palette: cpclib::image::ga::LockablePalette<C>,
    o: &dyn EventObserver
) -> anyhow::Result<()>
where
    C: AmstradColor
        + std::convert::TryFrom<AnyColor, Error = String>
        + cpclib::image::convert::lab::SnapToHardware
{
    o.emit_stdout(&format!(
        "Loading palette: ({}) {}\n",
        if palette.is_plus() {
            "Amstrad Plus"
        }
        else {
            "Amstrad CPC"
        },
        palette_ansi_colors_repr(&palette)
    ));

    let input_file = &args.source;
    let output_mode = args.mode;
    let mut transformations = TransformationsList::default();

    if args.skip_odd_pixels {
        transformations = transformations.skip_odd_pixels();
    }
    // --columnstart/--linestart/--columnskept/--lineskept crop the SOURCE
    // picture. In the exact-transfer pipeline its pixels are the pixels of
    // the result, so the crop is a transformation as any other. In the
    // true-color pipeline the picture is resized first: there the crop is
    // given to the conversion, which applies it before the resize (as a
    // transformation it would cut the resized picture, with numbers meant for
    // the source).
    let crop_x = args.column_start;
    let crop_y = args.line_start;
    let crop_width = args.columns_kept;
    let crop_height = args.lines_kept;
    let true_color = args.wants_true_color();
    let source_crop = (true_color
        && (crop_x.is_some() || crop_y.is_some() || crop_width.is_some() || crop_height.is_some()))
    .then(|| {
        cpclib::image::convert::SourceCrop {
            x: crop_x.unwrap_or(0),
            y: crop_y.unwrap_or(0),
            width: crop_width,
            height: crop_height
        }
    });
    if !true_color {
        let as_u16 = |v: u32| v.min(u16::MAX as u32) as u16;
        if let Some(v) = crop_x {
            transformations = transformations.column_start(as_u16(v));
        }
        if let Some(v) = crop_y {
            transformations = transformations.line_start(as_u16(v));
        }
        if let Some(v) = crop_width {
            transformations = transformations.columns_kept(as_u16(v));
        }
        if let Some(v) = crop_height {
            transformations = transformations.lines_kept(as_u16(v));
        }
    }

    let missing_pen = args.missing_pen.map(Pen::from);

    let crop_if_too_large = args.crop_if_too_large;
    let output_format = get_output_format(args).map_err(anyhow::Error::msg)?;
    let mode: Mode = output_mode.into();

    let conversion = if true_color {
        let (target_width, target_height) = match &output_format {
            OutputFormat::CPCMemory {
                output_dimension, ..
            } => {
                (
                    output_dimension.width(mode) as u32,
                    output_dimension.height() as u32
                )
            },
            _ => {
                let (source_width, source_height) = image::image_dimensions(input_file)?;
                // (the size of what the crop keeps, when there is one)
                let (source_width, source_height) = match &source_crop {
                    Some(crop) => {
                        let (_, _, width, height) = crop.resolve(source_width, source_height);
                        (width, height)
                    },
                    None => (source_width, source_height)
                };
                let out_size = args.out_size();
                (
                    out_size.and_then(|o| o.out_width).unwrap_or(source_width),
                    out_size.and_then(|o| o.out_height).unwrap_or(source_height)
                )
            }
        };

        let (matrix, built_palette) = cpclib::image::convert::convert_true_color::<C, _>(
            input_file,
            mode,
            cpclib::image::convert::TrueColorParams {
                source_crop,
                resize_filter: args
                    .resize_filter
                    .unwrap_or(cpclib::image::convert::ResizeFilter::Lanczos3),
                dither: args
                    .dither
                    .unwrap_or(cpclib::image::convert::DitherAlgorithm::OrderedArbitrary),
                max_colors: args.colors.map(usize::from),
                hint: palette,
                target_width,
                target_height,
                bayer_size: 8,
                prefer_neutral_palette: args.prefer_neutral_palette,
                prefer_salient_palette: args.prefer_salient_palette,
                palette_algorithm: args.palette_algorithm.unwrap_or_default(),
                edge_aware_dither: args.dither_edge_aware
            }
        )?;

        ImageConverter::convert_from_matrix(
            matrix,
            ConvertParams {
                palette: cpclib::image::ga::LockablePalette::locked(built_palette),
                mode,
                transformations,
                crop_if_too_large,
                missing_pen,
                o
            },
            output_format
        )?
    }
    else {
        ImageConverter::convert(
            input_file,
            ConvertParams {
                palette,
                mode,
                transformations,
                crop_if_too_large,
                missing_pen,
                o
            },
            output_format
        )?
    };

    match args.command.as_ref().expect("a command is wanted") {
        Img2CpcCommand::Sprite(sprite) => save_sprite(args, sprite, &conversion),
        Img2CpcCommand::Tile(tile) => save_tiles(tile, &conversion),
        Img2CpcCommand::Scr(scr) => save_scr(scr, &conversion, o),
        Img2CpcCommand::Exec { fname } => {
            let folder = match fname.parent() {
                Some(folder) if folder != "" => folder.canonicalize_utf8()?,
                _ => Utf8PathBuf::from_path_buf(std::env::current_dir()?).unwrap()
            };
            let name = fname.file_name().unwrap_or(fname.as_str());
            displayer(name, output_mode, &conversion).save_in_folder(folder, o)?;
            Ok(())
        },
        Img2CpcCommand::Dsk { fname } => {
            // TODO manage the presence/absence of file in the dsk, the choice of filename and so on
            let file = displayer("test.bin", output_mode, &conversion);

            let mut dsk = if Utf8Path::new(fname).exists() {
                ExtendedDsk::open(fname).unwrap()
            }
            else {
                ExtendedDsk::default()
            };
            dsk.add_amsdos_file(
                &file,
                Head::A,
                false,
                false,
                AmsdosAddBehavior::ReplaceAndEraseIfPresent
            )
            .unwrap();
            dsk.save(fname).unwrap();
            Ok(())
        },
        Img2CpcCommand::Sna { fname } => {
            let (sna, version) = snapshot(output_mode, &conversion);
            sna.save(fname, version)
                .expect("Unable to save the snapshot");
            Ok(())
        },
        #[cfg(feature = "xferlib")]
        Img2CpcCommand::M4 { address, .. } => {
            let (sna, version) = snapshot(output_mode, &conversion);
            let mut f = tempfile::Builder::new()
                .suffix(".sna")
                .tempfile()
                .expect("Unable to create the temporary file");
            sna.write_all(f.as_file_mut(), version)
                .expect("Unable to write the sna in the temporary file");

            CpcXfer::new(address)
                .upload_and_run(f.path(), None)
                .expect("An error occurred while transferring the snapshot");
            Ok(())
        }
    }
}

fn save_sprite<C: AmstradColor>(
    args: &Img2CpcArgs,
    sprite_args: &SpriteArgs,
    conversion: &Output<C>
) -> anyhow::Result<()> {
    // TODO share code with the tiles
    let (Output::Sprite(sprite) | Output::SpriteAndMask { sprite, .. }) = conversion
    else {
        unreachable!("{conversion:?} not handled")
    };

    // Save the binary data of the palette if any
    export_palette(&sprite_args.export, &sprite.palette().clone().into_any())?;

    // Save the binary data of the sprite
    if let Some(sprite_fname) = &sprite_args.output {
        sprite
            .save_sprite(sprite_fname)
            .expect("Unable to create the sprite file");
    }

    if let Some(conf_fname) = &sprite_args.configuration {
        let mut file = File::create(conf_fname).expect("Unable to create the configuration file");
        let fname = Utf8Path::new(conf_fname)
            .file_stem()
            .unwrap()
            .replace(".", "_");
        writeln!(&mut file, "{}_WIDTH equ {}", fname, sprite.bytes_width()).unwrap();
        writeln!(&mut file, "{}_HEIGHT equ {}", fname, sprite.height()).unwrap();
    }

    // handle the additional mask stuff
    if let Output::SpriteAndMask { mask, sprite } = conversion {
        if let Some(mask_fname) = &sprite_args.mask {
            mask.save_sprite(mask_fname)
                .expect("Unable to create the mask file");
        }

        if let Some(code_fname) = &sprite_args.code {
            assert_eq!(
                mask.encoding(),
                SpriteEncoding::Linear,
                "Need to implement the other cases when needed"
            );

            let r1 = sprite_args
                .r1
                .unwrap_or(if args.overscan || args.fullscreen {
                    96 / 2
                }
                else {
                    80 / 2
                });
            anyhow::ensure!(
                r1 == 32,
                "--code only handles the screens of 32 characters (--r1 32), not {r1}"
            );
            let label = sprite_args
                .label
                .clone()
                .unwrap_or_else(|| code_fname.replace('.', "_"));

            // generate the code
            let compiler = match sprite_args.kind {
                SpriteCodeKind::Masked => cpclib::sprite_compiler::standard_sprite_compiler,
                SpriteCodeKind::BackupAndMasked => anyhow::bail!("backup+masked is not finished")
            };
            compiler(&label, sprite, mask, r1)
                .save(code_fname)
                .expect("Unable to save generated code");
        }
    }

    Ok(())
}

fn save_tiles<C: AmstradColor>(args: &TileArgs, conversion: &Output<C>) -> anyhow::Result<()> {
    // TODO share code with the sprites
    let Output::TilesList {
        palette,
        list: tile_set,
        ..
    } = conversion
    else {
        unreachable!()
    };

    // Save the palette
    export_palette(&args.export, &palette.clone().into_any())?;

    // Save the binary data of the tiles
    let tile_fname = Utf8Path::new(&args.output);
    let base = tile_fname.with_extension("").to_string();
    let extension = tile_fname.extension().unwrap_or("");
    for (i, data) in tile_set.iter().enumerate() {
        let current_filename = format!("{base}_{i:03}.{extension}");
        let mut file = File::create(current_filename.clone())
            .unwrap_or_else(|_| panic!("Unable to build {current_filename}"));
        file.write_all(data).unwrap();
    }
    Ok(())
}

fn save_scr<C: AmstradColor>(
    args: &ScrArgs,
    conversion: &Output<C>,
    o: &dyn EventObserver
) -> anyhow::Result<()> {
    match conversion {
        Output::CPCMemoryStandard(scr, palette) => {
            let scr = if args.compress {
                ocp::compress(scr, o)
            }
            else {
                scr.to_vec()
            };

            fs_err::write(&args.output, &scr)?;

            export_palette(&args.export, &palette.clone().into_any())
        },

        Output::CPCMemoryOverscan(scr1, scr2, palette) => {
            if args.compress {
                anyhow::bail!("--compress does not handle the overscan screens");
            }

            let mut buffer = File::create(&args.output)?;
            buffer.write_all(scr1)?;
            if let Some(scr2) = scr2 {
                buffer.write_all(scr2)?;
            }
            export_palette(&args.export, &palette.clone().into_any())
        },

        _ => unreachable!()
    }
}

/// The AMSDOS file that displays the picture.
fn displayer<C: AmstradColor>(filename: &str, mode: u8, conversion: &Output<C>) -> AmsdosFile {
    let code = match conversion {
        Output::CPCMemoryStandard(memory, pal) => {
            standard_linked_code(mode, &pal.clone().into_any(), memory)
        },

        Output::CPCMemoryOverscan(_memory1, _memory2, _pal) => unimplemented!(),

        _ => unreachable!()
    };

    assemble_to_amsdos_file(&code, filename, Default::default()).unwrap()
}

/// The snapshot that displays the picture, and the version to save it in.
fn snapshot<C: AmstradColor>(
    output_mode: u8,
    conversion: &Output<C>
) -> (Snapshot, sna::SnapshotVersion) {
    let (palette, code) = match conversion {
        Output::CPCMemoryStandard(_memory, pal) => {
            let pal = pal.clone().into_any();
            let code = assemble(&standard_display_code(output_mode, &pal)).unwrap();
            (pal, code)
        },

        Output::CPCMemoryOverscan(_memory1, _memory2, pal) => {
            let pal = pal.clone().into_any();
            let code = assemble(&fullscreen_display_code(output_mode, 96 / 2, &pal)).unwrap();
            (pal, code)
        },

        _ => unreachable!()
    };

    // Create a snapshot with a standard screen
    let mut sna = Snapshot::default();

    match conversion {
        Output::CPCMemoryStandard(memory, _) => {
            sna.add_data(memory.as_ref(), 0xC000)
                .expect("Unable to add the image in the snapshot");
        },
        Output::CPCMemoryOverscan(memory1, memory2, _) => {
            sna.add_data(memory1.as_ref(), 0x8000)
                .expect("Unable to add the image in the snapshot");

            if let Some(memory2) = memory2 {
                sna.add_data(memory2.as_ref(), 0xC000)
                    .expect("Unable to add the image in the snapshot");
            }
        },
        _ => unreachable!()
    };

    sna.add_data(&code, 0x1000).unwrap();
    sna.set_value(SnapshotFlag::Z80_PC, 0x1000).unwrap();

    // The ASIC has its own 6845, and an emulator has to be told to use
    // it - the display code we just generated talks to hardware a plain
    // CPC does not have. Both fields only exist from version 3 of the
    // snapshot format, so a Plus snapshot is saved as V3.
    let is_plus = matches!(palette, AnyPalette::Asic(_));
    let sna_version = if is_plus {
        sna.set_value(SnapshotFlag::CPC_TYPE, 4).unwrap(); // 6128 Plus
        sna.set_value(SnapshotFlag::CRTC_TYPE, 3).unwrap();
        sna::SnapshotVersion::V3
    }
    else {
        sna.set_value(SnapshotFlag::CPC_TYPE, 0).unwrap(); // CPC464
        sna.set_value(SnapshotFlag::CRTC_TYPE, 0).unwrap();
        sna::SnapshotVersion::V2
    };

    // A Plus palette does not fit these registers; its display code
    // installs it through the ASIC instead.
    if let Some(inks) = palette.gate_array_bytes() {
        sna.set_value(SnapshotFlag::GA_PAL(Some(16)), 0x54).unwrap();
        for (i, ink) in inks.iter().enumerate().take(16) {
            sna.set_value(SnapshotFlag::GA_PAL(Some(i)), u16::from(*ink))
                .unwrap();
        }
    }

    (sna, sna_version)
}

impl Img2CpcArgs {
    /// The size to resize the sprite or the tiles to.
    fn out_size(&self) -> Option<&OutSizeArgs> {
        match &self.command {
            Some(Img2CpcCommand::Sprite(sprite)) => Some(&sprite.out_size),
            Some(Img2CpcCommand::Tile(tile)) => Some(&tile.out_size),
            _ => None
        }
    }

    /// Any true-color-specific flag, on the top-level command or (for
    /// `--out-width`/`--out-height`) the `sprite`/`tile` subcommand, switches
    /// this run from the exact-transfer pipeline to the true-color one - there
    /// is no single master flag.
    fn wants_true_color(&self) -> bool {
        self.dither.is_some()
            || self.resize_filter.is_some()
            || self.colors.is_some()
            || self.prefer_neutral_palette
            || self.prefer_salient_palette
            || self.palette_algorithm.is_some()
            || self.dither_edge_aware
            || self
                .out_size()
                .is_some_and(|size| size.out_width.is_some() || size.out_height.is_some())
    }
}

/// Decode CPC bytes back into an image, using the palette they were encoded
/// with - whichever machine that palette belongs to.
fn cpc2img_decode<C: AmstradColor>(
    command: Cpc2ImgCommand,
    data: &[u8],
    mode: Mode,
    palette: &cpclib::image::ga::Palette<C>
) -> cpclib::image::image::ColorMatrix<C> {
    match command {
        Cpc2ImgCommand::Sprite { width } => {
            cpclib::image::image::ColorMatrix::from_sprite(data, width as _, mode, palette)
        },
        Cpc2ImgCommand::Screen { width } => {
            cpclib::image::image::ColorMatrix::from_screen(data, width as _, mode, palette)
        },
        Cpc2ImgCommand::Palette => unreachable!("it has no palette to be decoded with")
    }
}

pub fn process_cpc2img(args: &Cpc2ImgArgs) -> anyhow::Result<()> {
    let Some(command) = args.command
    else {
        anyhow::bail!("you have not specified what to read: palette, sprite or screen");
    };
    let output_fname = &args.output;
    let mode = Mode::from(args.mode);

    let mode0ratio = args.mode0ratio;
    // read the data file
    let data = fs_err::read(&args.input)?;

    // remove header if any
    let data = if data.len() >= 128
        && cpclib::disc::amsdos::AmsdosHeader::from_buffer(&data).is_checksum_valid()
        && data[..128].iter().map(|&b| b as usize).sum::<usize>() != 0
    {
        &data[128..]
    }
    else {
        &data
    };

    // Rendering a palette file as an image is a Gate Array affair: both formats
    // it reads (my 17-byte one, and OCP's) store ink numbers. It also ignores
    // the palette the user asked for - the file *is* the palette.
    if matches!(command, Cpc2ImgCommand::Palette) {
        let palettes = if data.len() % 17 == 0 {
            // this is my gate array format
            data.chunks(17)
                .map(|p| {
                    let inks = p.iter().map(|b| Ink::from(*b));
                    PaletteInk::from_iter(inks)
                })
                .collect_vec()
        }
        else {
            // this is the real OCP format
            OcpPalette::from_buffer(data)
                .map_err(anyhow::Error::msg)?
                .palettes()
                .iter()
                .cloned()
                .collect_vec()
        };

        let rows = palettes
            .into_iter()
            .map(|p| ColorMatrix::from_palette(&p, 32))
            .collect_vec();

        let mut matrix = ColorMatrix::vstack(&rows);
        if mode0ratio {
            matrix.double_horizontally();
        }
        matrix
            .as_image()
            .save(output_fname)
            .expect("Error while saving the file");
        return Ok(());
    }

    match get_requested_palette(&args.palette)? {
        AnyLockablePalette::GateArray(palette) => {
            let mut matrix = cpc2img_decode(command, data, mode, palette.as_palette());
            if mode0ratio {
                matrix.double_horizontally();
            }
            matrix
                .as_image()
                .save(output_fname)
                .expect("Error while saving the file");
        },
        AnyLockablePalette::Asic(palette) => {
            let mut matrix = cpc2img_decode(command, data, mode, palette.as_palette());
            if mode0ratio {
                matrix.double_horizontally();
            }
            matrix
                .as_image()
                .save(output_fname)
                .expect("Error while saving the file");
        }
    }

    Ok(())
}

pub fn process_img2cpc(args: &Img2CpcArgs, o: &dyn EventObserver) -> anyhow::Result<()> {
    if args.command.is_none() {
        o.emit_stderr("[ERROR] you have not specified any action to do.");
        std::process::exit(exitcode::USAGE);
    }

    // A rejected combination of flags is a user error, not a bug: hand it back
    // to `main` to be printed, rather than unwinding with a backtrace over it.
    // (The observer this runs with discards what it is given, so reporting it
    // here would report it to nobody.)
    convert(args, o)?;

    #[cfg(feature = "xferlib")]
    if let Some(Img2CpcCommand::M4 {
        #[cfg(feature = "watch")]
        watch,
        ..
    }) = &args.command
    {
        o.emit_stderr("hmmm seems to not be coded yet");
        #[cfg(feature = "watch")]
        if *watch {
            let (tx, rx) = std::sync::mpsc::channel();
            let mut watcher: RecommendedWatcher = RecommendedWatcher::new(
                move |res| tx.send(res).unwrap(),
                notify::Config::default()
            )?;
            watcher.watch(args.source.as_std_path(), RecursiveMode::NonRecursive)?;

            for res in rx {
                match res {
                    Ok(notify::event::Event {
                        kind: notify::event::EventKind::Modify(_),
                        ..
                    })
                    | Ok(notify::event::Event {
                        kind: notify::event::EventKind::Create(_),
                        ..
                    }) => {
                        if let Err(e) = convert(args, o) {
                            return Err(Error::msg(format!(
                                "[ERROR] Unable to convert the image {e}"
                            )));
                        }
                    },
                    _ => {}
                }
            }
        }
    }

    Ok(())
}

impl FadePaletteArgs {
    pub fn to_lockable_palette(&self) -> Result<LockablePalette, AmsdosError> {
        requested_inks(self.pens.as_deref(), self.pal.as_deref(), &self.inks, false)
    }
}

/// Algorithm to use for fade generation.
#[derive(clap::Subcommand, Clone, Debug)]
pub enum FadeAlgorithm {
    /// Use the algorithm described in http://cpc.sylvestre.org/technique/technique_coul5.html
    #[command(alias = "superlsy")]
    Rgb
}

/// Arguments for the fade tool.
#[derive(clap::Parser, Clone, Debug)]
#[command(name = "fade")]
pub struct FadeArgs {
    /// Use symbols in assembly generated code
    #[arg(long)]
    pub symbols: bool,

    /// Preview the generated palette in the terminal
    #[arg(long)]
    pub preview: bool,

    /// Filename to store the result. Console otherwise
    #[arg(short = 'o', long)]
    pub output: Option<String>,

    #[command(flatten)]
    pub palette: FadePaletteArgs,

    #[command(subcommand)]
    pub algorithm: FadeAlgorithm
}

/// Process the fade command with the given parsed arguments.
pub fn fade_process(args: &FadeArgs, o: &dyn EventObserver) -> Result<(), String> {
    let palette = args
        .palette
        .to_lockable_palette()
        .map_err(|e| e.to_string())?;

    let fades = match &args.algorithm {
        FadeAlgorithm::Rgb => palette.rgb_fadout()
    };

    let content = if args.symbols {
        fade_output_symbols_assembly(&fades)
    }
    else {
        fade_output_ga_assembly(&fades)
    };

    if let Some(fname) = &args.output {
        fs_err::write(fname, &content).expect("Error while saving file");
    }
    else {
        o.emit_stdout(&content);
    }

    if args.preview {
        fade_display_preview(&fades, o);
    }

    Ok(())
}

pub fn fade_build_args() -> Command {
    use clap::CommandFactory;
    FadeArgs::command()
        // subcommand_required(true) would forbid the use of --help
        .subcommand_required(false)
}

fn fade_output_ga_assembly(palettes: &[PaletteInk]) -> String {
    palettes
        .iter()
        .map(|palette| {
            let repr = palette
                .inks()
                .into_iter()
                .map(|ink: Ink| ink.gate_array_value())
                .map(|ga| format!("0x{ga:x}"))
                .join(",");
            format!("\tdb {repr}")
        })
        .join("\n")
        + "\n"
}

fn fade_output_symbols_assembly(palettes: &[PaletteInk]) -> String {
    palettes
        .iter()
        .map(|palette| {
            let repr = palette
                .inks()
                .into_iter()
                .map(|ink: Ink| format!("GA_{ink}"))
                .join(",");
            format!("\tdb {repr}")
        })
        .join("\n")
        + "\n"
}

fn palette_ansi_colors<C: AmstradColor>(palette: &Palette<C>) -> Vec<DynColors> {
    palette
        .colors()
        .into_iter()
        .map(|color| color.owo_color())
        .collect_vec()
}

fn palette_ansi_colors_repr<C: AmstradColor>(palette: &Palette<C>) -> String {
    palette_ansi_colors(palette)
        .into_iter()
        .map(|color| format!("{}", "   ".on_color(color)))
        .join(" ")
}

fn fade_display_preview<C: AmstradColor>(palettes: &[Palette<C>], o: &dyn EventObserver) {
    for palette in palettes {
        o.emit_stdout(&format!("{}\n", palette_ansi_colors_repr(palette)));
    }
}

pub fn fade_handle_matches(
    matches: &clap::ArgMatches,
    o: &dyn EventObserver
) -> Result<(), String> {
    use clap::FromArgMatches;
    let args = FadeArgs::from_arg_matches(matches).map_err(|e| e.to_string())?;
    fade_process(&args, o)
}

#[cfg(test)]
mod plus_display_code_tests {
    //! The Z80 that installs a palette, for each machine.

    use cpclib::image::asic::{AsicColor, AsicColorComponent};
    use cpclib::image::ga::{AnyPalette, Palette};
    use cpclib::{Ink, Pen};

    use super::*;

    fn asic_palette() -> AnyPalette {
        let mut palette = Palette::<AsicColor>::empty();
        for pen in 0..16u8 {
            palette.set(
                pen as i32,
                AsicColor::new(
                    AsicColorComponent::from(pen),
                    AsicColorComponent::from(0u8),
                    AsicColorComponent::from(0xFu8)
                )
            );
        }
        AnyPalette::Asic(palette)
    }

    fn gate_array_palette() -> AnyPalette {
        let mut palette = Palette::<Ink>::empty();
        for pen in 0..16u8 {
            palette.set(pen as i32, Ink::from(pen));
        }
        AnyPalette::GateArray(palette)
    }

    /// The Gate Array path must be untouched by the Plus work: 16 `out`s
    /// through `0x7f00`, and no data hanging off the end of the routine.
    #[test]
    fn a_gate_array_palette_is_still_written_pen_by_pen() {
        let code = fullscreen_display_code(0, 48, &gate_array_palette());
        assert_eq!(code.matches("out (c), a").count(), 16, "{code}");
        assert!(!code.contains("palette_tab"), "{code}");
        assemble(&code).expect("the Gate Array display code must assemble");
    }

    /// The Plus path unlocks the ASIC, copies 32 bytes to `0x6400`, and locks
    /// it again.
    #[test]
    fn an_asic_palette_is_copied_through_the_asic() {
        let code = fullscreen_display_code(0, 48, &asic_palette());
        for expected in [
            "ld bc, 0x7fb8",
            "ld hl, palette_tab",
            "ld de, 0x6400",
            "ld bc, 32",
            "ldir",
            "ld bc, 0x7fa0"
        ] {
            assert!(code.contains(expected), "missing `{expected}` in:\n{code}");
        }
        assemble(&code).expect("the ASIC display code must assemble");
    }

    /// The 32 bytes are data. They must sit *after* the `jp` that closes the
    /// display loop, never in its path.
    #[test]
    fn the_asic_palette_bytes_come_after_the_final_jump() {
        let code = fullscreen_display_code(0, 48, &asic_palette());
        let jump = code
            .rfind("jp frame_loop")
            .expect("the display loop must end with its jump");
        let table = code
            .find("\npalette_tab\n")
            .expect("the bytes must be labelled");
        assert!(
            table > jump,
            "palette_tab is emitted before the routine's final jump:\n{code}"
        );
    }

    /// A snapshot's `GA_PAL` registers cannot carry 12-bit colours, so the
    /// standard routine has to install a Plus palette itself - whereas for the
    /// Gate Array the snapshot still does it.
    #[test]
    fn the_standard_routine_installs_only_what_a_snapshot_cannot() {
        let asic = standard_display_code(0, &asic_palette());
        assert!(asic.contains("ldir"), "{asic}");
        assemble(&asic).expect("the standard ASIC display code must assemble");

        let ga = standard_display_code(0, &gate_array_palette());
        assemble(&ga).expect("the standard Gate Array display code must assemble");
    }

    /// The exported bytes are the ones the routine copies, in `.kit` order.
    #[test]
    fn the_emitted_bytes_are_the_palette_itself() {
        let palette = asic_palette();
        let bytes = palette.asic_bytes().unwrap();
        assert_eq!(bytes.len(), 32);
        // pen 3 was built as red=3, green=0, blue=15
        assert_eq!(bytes[6], 0x3F, "byte 0 packs red then blue");
        assert_eq!(bytes[7], 0x00, "byte 1 holds green alone");
        let _ = Pen::from(3);
    }
}
