//! The C compiler as a task

use assert_cmd::Command;
use camino::Utf8Path;
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;

fn bndbuild(dir: &Utf8Path, target: &str) -> assert_cmd::assert::Assert {
    Command::cargo_bin("bndbuild")
        .unwrap()
        .current_dir(dir)
        .args(["-f", "bndbuild.yml", target])
        .assert()
}

#[test]
fn the_mixed_example_is_built() {
    let tmp = camino_tempfile::tempdir().unwrap();
    let example = Utf8Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cpclib-highlevel/cpclib-cc/examples/mixed");
    for file in ["bndbuild.yml", "main.c", "raster.asm"] {
        fs_err::copy(example.join(file), tmp.path().join(file)).unwrap();
    }
    for target in ["mixed.sna", "mixed.dsk"] {
        bndbuild(tmp.path(), target).success();
        assert!(tmp.path().join(target).exists());
    }
}

/// Images, tables made while compiling, exact frames, and no assembly
#[test]
fn the_demo_is_built_from_its_images() {
    let tmp = camino_tempfile::tempdir().unwrap();
    let example = Utf8Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cpclib-highlevel/cpclib-cc/examples/logon");
    fs_err::create_dir(tmp.path().join("assets")).unwrap();
    for file in [
        "bndbuild.yml",
        "logon.c",
        "assets/logo.png",
        "assets/eyes.png",
        "assets/font.png",
        "assets/player.bin",
        "assets/music.bin"
    ] {
        fs_err::copy(example.join(file), tmp.path().join(file)).unwrap();
    }
    bndbuild(tmp.path(), "logon.dsk").success();
    assert!(tmp.path().join("logon.dsk").exists());
}

/// One line of pixels, drawn in exact time, and a player in assembly
#[test]
fn the_demo_with_bars_is_built() {
    let tmp = camino_tempfile::tempdir().unwrap();
    let example = Utf8Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cpclib-highlevel/cpclib-cc/examples/wunderbar");
    fs_err::create_dir(tmp.path().join("assets")).unwrap();
    for file in [
        "bndbuild.yml",
        "wunderbar.c",
        "assets/player.asm",
        "assets/music.bin"
    ] {
        fs_err::copy(example.join(file), tmp.path().join(file)).unwrap();
    }
    bndbuild(tmp.path(), "wunder.dsk").success();
    assert!(tmp.path().join("wunder.dsk").exists());
}

#[test]
fn an_error_shows_the_line_of_c() {
    let tmp = camino_tempfile::tempdir().unwrap();
    fs_err::write(
        tmp.path().join("bndbuild.yml"),
        "- tgt: a.sna\n  dep: a.c\n  cmd: cpcc a.c -o a.sna\n"
    )
    .unwrap();
    fs_err::write(
        tmp.path().join("a.c"),
        "void main(void) {\n  missing = 1;\n}\n"
    )
    .unwrap();
    let all = contains("`missing` is not declared").and(contains("a.c:2:3"));
    let assert = bndbuild(tmp.path(), "a.sna").failure();
    let output = assert.get_output();
    let text = [&output.stdout[..], &output.stderr[..]].concat();
    let text = String::from_utf8_lossy(&text);
    assert!(predicates::Predicate::eval(&all, &*text), "{text}");
}
