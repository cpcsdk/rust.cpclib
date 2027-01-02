//! Copies of structs, interrupts, alignment, banks and files

mod common;
use camino::{Utf8Path, Utf8PathBuf};
use camino_tempfile::tempdir;
use common::{PRELUDE, compile, error, execute, execute_with, run, values, with_stack};
use cpclib_amsdos::{AmsdosAddBehavior, AmsdosDisc, AmsdosFile, AmsdosFileName};
use cpclib_cc::{Error, Options, build};
use cpclib_disc::disc::Disc;
use cpclib_disc::edsk::Head;
use cpclib_disc::open_or_create_disc;

#[test]
fn structs_are_copied() {
    let types = "struct P { u8 x; u16 y; }; struct B { struct P p[3]; u8 end; };
                 struct S { u8 a[2]; }; struct P global = {1, 1000};
                 struct P *next(struct P *p) { out(77); return p + 1; }";
    assert_eq!(
        values(
            types,
            "struct P a = {3, 300}, b = a, c; struct P all[3]; struct P *p = all;
             out(b.x); out(b.y);
             c = b = global; out(a.y); out(b.y); out(c.x);
             *p++ = a; *p = c; out(all[0].y); out(all[1].y); out(p - all);
             all[2] = b.x ? a : b; out(all[2].y);
             *next(all) = a; out(all[1].x);
             struct B big, other; big.p[1] = global; big.end = 9; big.p[0] = big.p[1];
             other = big; out(other.p[0].y); out(other.end); out((other = big).p[1].x);
             struct S s = {{5, 6}}, t; t = s; out(t.a[0]); out(t.a[1]);"
        ),
        [
            3, 300, 300, 1000, 1, 300, 1000, 1, 300, 77, 3, 1000, 9, 1, 5, 6
        ]
    );
}

#[test]
fn structs_are_copied_while_compiling() {
    assert_eq!(
        values(
            "struct P { u8 x; u16 y; }; struct P t[4];
             __compile_time void make(void) {
                 struct P p = {1, 500}; for (u8 i = 0; i < 4; i++) { t[i] = p; p.y++; }
             }",
            "out(t[0].y); out(t[3].y); out(t[3].x);"
        ),
        [500, 503, 1]
    );
}

#[test]
fn wrong_copies_of_structs_are_refused() {
    let types = "struct P { u8 x; }; struct Q { u8 x; }; struct P p; struct Q q;";
    for (body, expected) in [
        ("p = q;", "`struct P` is expected, not `struct Q`"),
        ("p = 1;", "`struct P` is expected, not `int`"),
        ("out(p);", "a struct can only be copied"),
        ("(p = p) = p;", "cannot be modified"),
        ("&(p = p);", "has no address")
    ] {
        let message = error(&format!("{types} void main(void) {{ {body} }}"));
        assert!(message.contains(expected), "{body}: {message}");
    }
}

#[test]
fn interrupts_change_nothing_for_the_program() {
    let source = format!(
        "#include <cpc/hardware.h>\n{PRELUDE}
         volatile u16 ticks; static u8 colours[4] = {{1, 2, 3, 4}}; u16 total;
         static void work(u8 n) {{ for (u8 i = 0; i < n; i++) total += colours[i & 3] * n / 3; }}
         __interrupt void tick(void) {{ if (ticks == 60000u) return; ticks++; work(3); }}
         static u16 sum(u16 n) {{ u16 s = 0; for (u16 i = 1; i <= n; i++) s += i % 7 * 3; return s; }}
         void main(void) {{ __bare_metal {{
             set_interrupt(tick);
             out(sum(500)); while (ticks < 100) ; disable_interrupts(); u16 now = ticks;
             out(total == now * 6); out(sum(600)); out(ticks == now); set_interrupt(NULL);
             out(sum(700)); out(ticks == now);
         }} }}"
    );
    with_stack(move || {
        let sum = |n: u16| (1..=n).map(|i| i % 7 * 3).sum::<u16>();
        for optimise in [false, true] {
            let (code, _) =
                compile(&[("test.c", &source)], optimise, false).unwrap_or_else(|e| panic!("{e}"));
            for period in [2003, 3001, 10007] {
                assert_eq!(
                    execute_with(&code, Some(period)).values,
                    [sum(500), 1, sum(600), 1, sum(700), 1]
                );
            }
        }
    });
}

#[test]
fn interrupt_functions_are_checked() {
    let header = "#include <cpc/hardware.h>\n#include <stdio.h>\n";
    for (source, expected) in [
        (
            "static u8 twice(u8 x) { return x * 2; } u8 a;
             __interrupt void tick(void) { a = twice(a); }
             void main(void) { __bare_metal { set_interrupt(tick); } a = twice(3); }",
            "`twice` is used by the interrupt `tick` and by the rest of the program"
        ),
        (
            "__interrupt void tick(void) { putchar(65); }
             void main(void) { __bare_metal { set_interrupt(tick); } }",
            "`putchar` needs the firmware"
        ),
        (
            "__interrupt void tick(void) { } void main(void) { tick(); }",
            "only called by the interrupts"
        ),
        (
            "void tick(void) { } void main(void) { __bare_metal { set_interrupt(tick); } }",
            "is expected, not"
        ),
        (
            "__interrupt void tick(void) { } void main(void) { set_interrupt(tick); }",
            "`set_interrupt` is `__bare`"
        ),
        (
            "__interrupt u8 tick(void) { return 1; } void main(void) { }",
            "no argument and no result"
        ),
        ("__interrupt u8 x; void main(void) { }", "is for functions")
    ] {
        let message = error(&format!("{header}{source}"));
        assert!(message.contains(expected), "{source}: {message}");
    }
}

#[test]
fn the_registers_kept_by_an_interrupt() {
    let source = |body: &str| {
        format!(
            "#include <cpc/hardware.h>\n{PRELUDE}extern void music(void);\n
             __interrupt void tick(void) {{ {body} }}
             void main(void) {{ __bare_metal {{ set_interrupt(tick); }} }}
             #include_asm \"m.asm\"\n"
        )
        .replace("             #include", "#include")
    };
    let (plain, asm) = (source("*SCREEN = 1;"), source("music();"));
    with_stack(move || {
        for (source, index) in [(plain, false), (asm, true)] {
            let (_, asm) = compile(&[("t.c", &source), ("m.asm", "music: ret\n")], true, true)
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(asm.contains("push ix"), index, "{asm}");
            assert!(asm.contains("push hl"));
        }
    });
}

#[test]
fn variables_are_aligned() {
    assert_eq!(
        values(
            "u8 first; __align(256) u8 a[3] = {1, 2, 3}; static u8 b[5] __align(16); u8 last = 8;
             extern u8 c[]; __align(1024) u8 c[1];",
            "static __align(64) u8 d; first = 1; b[0] = 4; d = 5; c[0] = 6;
             out((u16)a & 255); out((u16)b & 15); out((u16)&d & 63); out((u16)c & 1023);
             out(a[2] + b[0] + d + c[0] + last);"
        ),
        [0, 0, 0, 0, 26]
    );
    for (declaration, expected) in [
        ("__align(3) u8 a;", "a power of two"),
        ("__align(0) u8 a;", "a power of two"),
        ("__align(2) void f(void);", "is for variables"),
        ("__align(2) extern u8 a __at(0x1000);", "gives its place"),
        ("void f(void) { __align(2) u8 a; }", "are for global")
    ] {
        let message = error(&format!("{declaration} void main(void) {{ }}"));
        assert!(message.contains(expected), "{declaration}: {message}");
    }
}

#[test]
fn banks_are_checked() {
    for (source, expected) in [
        (
            "__bank(0xC3) u8 a; void main(void) { }",
            "a bank is expected"
        ),
        (
            "__bank(0xC4) void main(void) { }",
            "`main` cannot be in a bank"
        ),
        (
            "__bank(0xC4) u8 a; __bank(0xC5) void f(void) { a = 1; } void main(void) { f(); }",
            "`a` is in the bank 0xC4, and `f` in the bank 0xC5"
        ),
        (
            "extern u8 set_bank(u8 b __reg(a)); __bank(0xC5) void f(void) { set_bank(0xC4); }
             void main(void) { f(); }",
            "it would remove itself"
        ),
        (
            "extern __bank(0xC5) void f(void); void main(void) { f(); }",
            "`f` is not written in C"
        ),
        (
            "__bank(0xC5) __interrupt void f(void) { } void main(void) { }",
            "cannot be in a bank"
        )
    ] {
        let message = error(source);
        assert!(message.contains(expected), "{source}: {message}");
    }
}

/// Without the firmware, the files are those of a loader of the user
#[test]
fn files_can_be_given_by_a_loader() {
    let source = |own: &str| {
        format!(
            "{own}\n#include <cpc/files.h>\n{PRELUDE}
             __bare void game(void) {{ u8 a[4]; out(load_file(\"a\", a)); }}
             void main(void) {{ __bare_metal {{ game(); }} }}"
        )
    };
    let own = "#define OWN_LOADER";
    let message = error(&source(""));
    assert!(
        message.contains("`load_file` needs the firmware"),
        "{message}"
    );
    // the one of AMSDOS does not replace it
    let message = error(&source(own));
    assert!(message.contains("`load_file` is used, but"), "{message}");
    let run = run(&format!(
        "{}\nu16 load_file(const char *name __reg(hl), void *to __reg(de)) {{ return *name; }}",
        source(own)
    ));
    assert_eq!(run.values, [97]);
}

#[test]
fn a_binary_has_no_bank() {
    with_stack(|| {
        let source = format!("{PRELUDE}__bank(0xC4) u8 a; void main(void) {{ a = 1; }}");
        let error = compile(&[("t.c", &source)], false, true).unwrap_err();
        assert!(matches!(error, Error::Usage(_)), "{error}");
    });
    // nothing is lost when nobody uses it
    let source = format!("{PRELUDE}__bank(0xC4) u8 a; void main(void) {{ out(1); }}");
    let code = with_stack(move || compile(&[("t.c", &source)], false, true).unwrap().0);
    assert_eq!(execute(&code).values, [1]);
}

/// Start the emulator
fn emulator(
    bemu: &str,
    start: &[&str],
    dsk: &Utf8Path,
    seconds: &str,
    end: &Utf8Path
) -> std::process::Child {
    std::process::Command::new(bemu)
        .args(start)
        .args([
            "--dsk",
            dsk.as_str(),
            "--seconds",
            seconds,
            "--every",
            seconds
        ])
        .args(["--save-sna", end.as_str(), "--screenshot"])
        .arg(end.with_extension("shots"))
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap()
}

/// What a program has left for us in its snapshot
fn results(end: &Utf8Path) -> Vec<i16> {
    let mut end = cpclib_sna::Snapshot::load(end).unwrap();
    end.unwrap_memory_chunks().unwrap();
    end.memory_dump().unwrap()[0x9F00..0x9F20]
        .chunks(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect()
}

/// `c/machine.c` with the real firmware and AMSDOS, from a snapshot and from a disc.
/// The emulator is given by `CPCLIB_BEMU`, the path of bemu.
#[test]
fn files_banks_and_interrupts_in_an_emulator() {
    let Ok(bemu) = std::env::var("CPCLIB_BEMU")
    else {
        eprintln!("skipped: CPCLIB_BEMU does not give the path of bemu");
        return;
    };
    let dir = tempdir().unwrap();
    let (sna, dsk) = (dir.path().join("game.sna"), dir.path().join("game.dsk"));
    for output in [sna.clone(), dsk.clone()] {
        let options = Options {
            inputs: vec![Utf8Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/c/machine.c")],
            org: 0x8000,
            ..Default::default()
        };
        with_stack(move || build(&options, &output).unwrap_or_else(|e| panic!("{e}")));
    }
    let sna_end = dir.path().join("sna_end.sna");
    let dsk_end = dir.path().join("dsk_end.sna");
    let mut runs = [
        (vec!["--sna", sna.as_str()], sna_end),
        (vec!["--type", "RUN\"GAME\\n"], dsk_end)
    ]
    .map(|(start, end)| {
        let run = emulator(&bemu, &start, &dsk, "22", &end);
        (run, end)
    });
    for (run, end) in &mut runs {
        assert!(run.wait().unwrap().success());
        let results = results(end);
        assert_eq!(
            results[..9],
            [-300, 9, 0, 14, 6, 1, 27, -300, 0],
            "what the program has computed"
        );
        // six by frame
        assert!(
            (290..=306).contains(&results[9]),
            "{} interrupts",
            results[9]
        );
        assert_eq!((results[10], results[15]), (3, 0x1234));
    }
}

/// The same program loads its files with AMSDOS, then with FDC Tools, of Targhan/Arkos:
/// only its build changes. A third one does it while the firmware never runs.
#[test]
fn files_are_loaded_with_and_without_the_firmware() {
    let dir = tempdir().unwrap();
    let path = |name: &str| -> Utf8PathBuf { dir.path().join(name) };
    let here = Utf8Path::new(env!("CARGO_MANIFEST_DIR"));
    let loader = "fdctools/loader.c";
    let programs = [
        ("amsdos.sna", vec!["tests/c/loading.c"]),
        ("fdctools.sna", vec!["tests/c/loading.c", loader]),
        ("bare.sna", vec!["tests/c/arkos.c", loader])
    ];
    for (output, inputs) in &programs {
        let output = path(output);
        let options = Options {
            inputs: inputs.iter().map(|i| here.join(i)).collect(),
            defines: (inputs.len() > 1)
                .then(|| "OWN_LOADER".into())
                .into_iter()
                .collect(),
            org: 0x8000,
            ..Default::default()
        };
        with_stack(move || {
            build(&options, &output).unwrap_or_else(|e| panic!("{e}"));
        });
    }
    // only one of the two loaders is there
    for (source, amsdos) in [("amsdos.asm", true), ("fdctools.asm", false)] {
        let asm = fs_err::read_to_string(path(source)).unwrap();
        assert_eq!(asm.contains("__rt_load:"), amsdos, "{source}");
        assert_eq!(asm.contains("ReadAmsdos.asm"), !amsdos, "{source}");
    }

    // the second one needs two entries of the directory
    let small: Vec<u8> = (0..700u32).map(|i| (i * 7 + 3) as u8).collect();
    let big: Vec<u8> = (0..20_000u32).map(|i| (i * i / 5 + i) as u8).collect();
    let dsk = path("files.dsk");
    let mut disc = open_or_create_disc(&dsk, false).unwrap();
    for (name, data) in [("SMALL.DAT", &small), ("BIG.DAT", &big)] {
        let name = AmsdosFileName::try_from(name).unwrap();
        let file = AmsdosFile::binary_file_from_buffer(&name, 0x1000, 0, data).unwrap();
        disc.add_amsdos_file(
            &file,
            Head::A,
            false,
            false,
            AmsdosAddBehavior::FailIfPresent
        )
        .unwrap();
    }
    disc.save(&dsk).unwrap();

    let Ok(bemu) = std::env::var("CPCLIB_BEMU")
    else {
        eprintln!("skipped: CPCLIB_BEMU does not give the path of bemu");
        return;
    };
    let sum = |data: &[u8]| {
        data.iter()
            .fold(0u16, |sum, b| sum.wrapping_mul(3).wrapping_add(*b as u16)) as i16
    };
    let expected = [
        700,
        sum(&small),
        20_000,
        sum(&big),
        // nothing is written after the end
        0xA5,
        // a missing file changes nothing
        0,
        sum(&big),
        700
    ];
    let mut runs = programs.map(|(sna, _)| {
        let end = path(&format!("end-{sna}"));
        let run = emulator(&bemu, &["--sna", path(sna).as_str()], &dsk, "20", &end);
        (sna, run, end)
    });
    for (name, run, end) in &mut runs {
        assert!(run.wait().unwrap().success());
        let results = results(end);
        assert_eq!(results[..8], expected, "{name}");
        assert_eq!(results[15], 0x1234, "{name} has not ended");
    }
}

/// 14 seconds of a loop that lasts one frame: one nop more or less by turn would be seen
#[test]
fn an_exact_loop_follows_the_screen() {
    let Ok(bemu) = std::env::var("CPCLIB_BEMU")
    else {
        eprintln!("skipped: CPCLIB_BEMU does not give the path of bemu");
        return;
    };
    let dir = tempdir().unwrap();
    let (sna, dsk) = (dir.path().join("frame.sna"), dir.path().join("none.dsk"));
    let options = Options {
        inputs: vec![Utf8Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/c/frame.c")],
        ..Default::default()
    };
    let output = sna.clone();
    with_stack(move || build(&options, &output).unwrap_or_else(|e| panic!("{e}")));
    open_or_create_disc(&dsk, false)
        .unwrap()
        .save(&dsk)
        .unwrap();
    let end = dir.path().join("end.sna");
    let status = emulator(&bemu, &["--sna", sna.as_str()], &dsk, "17", &end).wait();
    assert!(status.unwrap().success());
    let results = results(&end);
    assert_eq!(results[3], 0x1234, "the program has not ended");
    assert_eq!(
        results[..2],
        [0, 0],
        "turns that came too late, or too early"
    );
}
