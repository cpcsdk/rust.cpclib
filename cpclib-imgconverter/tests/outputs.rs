//! What `img2cpc` and `cpc2img` write, driven as from the command line.

use camino_tempfile::{Utf8TempDir, tempdir};
use cpclib_common::clap::Parser;
use cpclib_common::event::DiscardObserver;
use cpclib_imgconverter::{Cpc2ImgArgs, Img2CpcArgs, process_cpc2img, process_img2cpc};

const PICTURE: &str = "tests/plus_sprite.png";

fn img2cpc(dir: &Utf8TempDir, options: &[&str], command: &[&str]) -> anyhow::Result<()> {
    let line = ["img2cpc", "--mode", "0", "--colors", "8"]
        .iter()
        .chain(options)
        .chain(&[PICTURE])
        .chain(command)
        .map(|arg| arg.replace("DIR", dir.path().as_str()));
    process_img2cpc(&Img2CpcArgs::parse_from(line), &DiscardObserver)
}

fn size(dir: &Utf8TempDir, name: &str) -> u64 {
    std::fs::metadata(dir.path().join(name))
        .unwrap_or_else(|e| panic!("{name}: {e}"))
        .len()
}

#[test]
fn a_screen_with_its_palettes() {
    let dir = tempdir().unwrap();
    img2cpc(
        &dir,
        &[],
        &[
            "scr",
            "-o",
            "DIR/a.scr",
            "-p",
            "DIR/a.pal",
            "--kit",
            "DIR/a.kit",
            "-i",
            "DIR/a.inks",
            "--palette_fadeout",
            "DIR/a.fade",
            "--ink_fadeout",
            "DIR/a.ifade"
        ]
    )
    .unwrap();
    assert_eq!(size(&dir, "a.scr"), 16384);
    assert_eq!(size(&dir, "a.pal"), 17);
    assert_eq!(size(&dir, "a.kit"), 32);
    assert!(size(&dir, "a.inks") <= 17);
    assert_eq!(size(&dir, "a.fade") % 17, 0);
    assert!(size(&dir, "a.ifade") > 0);

    img2cpc(&dir, &[], &["scr", "--compress", "-o", "DIR/b.scr"]).unwrap();
    assert!(size(&dir, "b.scr") < 16384);
}

#[test]
fn a_plus_palette_has_no_ink_number() {
    let dir = tempdir().unwrap();
    let error = img2cpc(
        &dir,
        &["--plus"],
        &["scr", "-o", "DIR/a.scr", "-i", "DIR/a.inks"]
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("--inks"), "{error}");
}

#[test]
fn an_executable_and_a_disc() {
    let dir = tempdir().unwrap();
    img2cpc(&dir, &[], &["exec", "DIR/show.bin"]).unwrap();
    img2cpc(&dir, &[], &["dsk", "DIR/show.dsk"]).unwrap();
    assert!(size(&dir, "show.dsk") > 0);
    let written = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|f| f.unwrap().file_name().to_string_lossy().to_lowercase())
        .collect::<Vec<_>>();
    assert!(written.contains(&"show.bin".to_string()), "{written:?}");
}

#[test]
fn the_code_of_a_sprite_goes_without_its_mask() {
    let dir = tempdir().unwrap();
    let pens = ["--pens", "0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15"];
    let sprite = [
        "sprite",
        "--out-width",
        "32",
        "--out-height",
        "16",
        "--mask-color",
        "1",
        "--replacement-color",
        "0",
        "--code",
        "DIR/a.asm",
        "-o",
        "DIR/a.spr",
        "-c",
        "DIR/a.cfg"
    ];
    let error = img2cpc(&dir, &pens, &sprite).unwrap_err().to_string();
    assert!(error.contains("--r1 32"), "{error}");

    img2cpc(&dir, &pens, &[&sprite[..], &["--r1", "32"]].concat()).unwrap();
    assert!(size(&dir, "a.asm") > 0);
    assert_eq!(size(&dir, "a.spr"), 16 * 16);
    let conf = std::fs::read_to_string(dir.path().join("a.cfg")).unwrap();
    assert!(conf.contains("a_WIDTH equ 16"), "{conf}");
}

#[test]
fn a_screen_comes_back_as_an_image() {
    let dir = tempdir().unwrap();
    img2cpc(&dir, &[], &["scr", "-o", "DIR/a.scr", "-p", "DIR/a.pal"]).unwrap();
    let [pal, scr, png] = ["a.pal", "a.scr", "a.png"].map(|name| dir.path().join(name));
    let run = |command: &[&str]| {
        let line = [
            &[
                "cpc2img",
                "--ga-pal",
                pal.as_str(),
                scr.as_str(),
                png.as_str()
            ],
            command
        ]
        .concat();
        process_cpc2img(&Cpc2ImgArgs::parse_from(line))
    };
    run(&["screen"]).unwrap();
    assert!(size(&dir, "a.png") > 0);
    assert!(run(&[]).is_err(), "it has to be told what to read");
}
