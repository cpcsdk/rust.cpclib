//! Bugs found by a review, one test for each

mod common;
use common::{error, run, run_files, values};

#[test]
fn names_that_look_like_numbers() {
    assert_eq!(
        values(
            "u16 ch = 3; static u16 ah = 7; u8 each(u8 b) { u8 ch = b; return ch + 1; }
             static u8 beach(u8 dh) { static u8 bach = 1; bach += dh; return bach; } u8 user_ch = 50;",
            "u8 eh = 1; ch += 2; ah++; out(ch); out(ah); out(each(eh)); out(beach(2)); out(beach(2)); out(user_ch);"
        ),
        [5, 8, 2, 3, 5, 50]
    );
    // the prefix of a `static` name is the one of the file
    let run = run_files(&[(
        "fade.c",
        "extern void out(unsigned value __reg(hl)) __at(0xBE00);
         static unsigned ch = 7; void main(void) { ch = ch + 2; out(ch); }"
    )]);
    assert_eq!(run.values, [9]);
}

#[test]
fn generated_names_are_unique() {
    assert_eq!(
        values(
            "u8 f__x_1 = 5; u8 f__init2 = 6;
             void f(void) { static u8 x = 7; u8 t[2] = {1, 2}; out(f__x_1); out(x); out(f__init2); out(t[1]); }",
            "f();"
        ),
        [5, 7, 6, 2]
    );
    let run = run_files(&[(
        "main.c",
        "extern void out(unsigned value __reg(hl)) __at(0xBE00);
         static unsigned x_1 = 5; void main(void) { static unsigned x = 7; out(x_1); out(x); }"
    )]);
    assert_eq!(run.values, [5, 7]);
}

#[test]
fn the_optimiser_does_not_rely_on_addresses_that_move() {
    for n in (0..256).step_by(5).chain([62, 63, 64, 65, 66, 67]) {
        let found = values(
            "u8 t[4];",
            &format!("u8 i = 1; t[i++] += {n}; out(t[1]); if (i == 3) out(9);")
        );
        assert_eq!(found, [n as u16]);
    }
}

#[test]
fn arguments_of_a_recursive_call_have_effects() {
    assert_eq!(
        values(
            "u8 g; u16 f(u16 n) { u16 r; g = 1; if (!n) return 0; r = f(--n); return r + n + 1; }
             u16 sum(const u8 *p) { u16 v = *p; if (*p) v += sum(++p); return v + *p; }",
            "out(f(4)); out(sum(\"\\001\\002\\003\"));"
        ),
        [10, 11]
    );
}

#[test]
fn addresses_of_locals_in_recursive_functions() {
    for body in [
        "u8 t[3]; u8 i = 1; add(&t[i], n); if (n) r(n - 1); return t[1];",
        "u8 t[2][2]; add(t[0], n); if (n) r(n - 1); return t[0][0];",
        "struct { u8 k; u8 a[2]; } s; add(s.a, n); if (n) r(n - 1); return s.a[0];",
        "u8 x; u8 *p = &x; if (n) r(n - 1); return *p;"
    ] {
        let message = error(&format!(
            "void add(u8 *p, u8 n) {{ *p = n; }} u8 r(u8 n) {{ {body} }} void main(void) {{ r(2); }}"
        ));
        assert!(message.contains("`r` is recursive"), "{message}");
    }
    assert_eq!(
        values(
            "u8 g; u8 r(u8 n) { u8 t[3]; u8 i = n; g = 1; t[1] = sizeof t; t[i] = n; if (n) r(n - 1); return t[n] * 10 + t[1]; }",
            "out(r(2));"
        ),
        [23]
    );
}

#[test]
fn the_firmware_is_not_hidden_by_pointers() {
    for source in [
        "#include <cpc/firmware.h>\nvoid (*p)(void) = TXT_CLEAR_WINDOW;
         void main(void) { __bare_metal { p(); } }",
        "#include <cpc/firmware.h>\nvoid (*t[2])(void) = {TXT_CLEAR_WINDOW, SCR_CLEAR};
         void main(void) { __bare_metal { t[1](); } }",
        "#include <stdio.h>\nvoid (*p)(const void *) = (void (*)(const void *))puts;
         void main(void) { __bare_metal { p(\"a\"); } }",
        "#include <stdio.h>\nvoid *q = (void *)puts; 
         void main(void) { void (*p)(u8) = (void (*)(u8))q; __bare_metal { p(1); } }"
    ] {
        let message = error(source);
        assert!(message.contains("needs the firmware"), "{message}");
    }
}

#[test]
fn constants_that_do_not_fit_in_an_int() {
    assert_eq!(
        values(
            "enum { SCREEN = 0xC000, NEXT }; int x = 5; int y = -32768;",
            "out(SCREEN >> 8); out(SCREEN / 2); out((u16)x < SCREEN); out(NEXT); out(x > -32768); out(y == -32768);
             out(40000 / 2); u16 w = 50000; out(w > 40000); out(w / 25000);"
        ),
        [192, 24576, 1, 0xC001, 1, 1, 20000, 1, 2]
    );
    // as in C, they are `long`
    assert_eq!(
        values(
            "volatile int x = -5;",
            "out(x < 40000); out(40000 == x); out(x / 40000); out((u16)x > 40000);"
        ),
        [1, 0, 0, 1]
    );
}

#[test]
fn big_arrays_while_compiling() {
    assert_eq!(
        values(
            "u16 n; u16 back; u16 far;
             __compile_time void f(void) {
                static u8 big[40000]; u8 *p;
                for (p = big; p < big + 40000; p += 8) n++;
                for (p = big; p != big + 33000; p += 8) ; far = p - big;
                for (p = big + 3; p >= big; p--) back++; }",
            "out(n); out(back); out(far);"
        ),
        [5000, 4, 33000]
    );
}

#[test]
fn the_library_and_the_user() {
    let run = run(
        "#include <stdio.h>\nu8 count; int putchar(unsigned char c) { count++; out(c); return c; }
         void main(void) { putchar('x'); puts(\"a\"); out(count); }"
    );
    assert_eq!((run.values, &*run.text), (vec![120, 1], "a\r\n"));
    let run = run_files(&[
        (
            "main.c",
            "#include <string.h>\nextern void out(unsigned value __reg(hl)) __at(0xBE00);
             unsigned char t[2];\n#include_asm \"my.asm\"\n
             void main(void) { memset(t, 1, 2); out(t[1]); }"
        ),
        ("my.asm", "memset:\n inc hl : ld (hl),77\n ret\n")
    ]);
    assert_eq!(run.values, [77]);
}

#[test]
fn nested_assembly_files() {
    let run = run_files(&[
        (
            "main.c",
            "extern void out(unsigned value __reg(hl)) __at(0xBE00);
             extern void go(void); unsigned v = 12; void from_c(void) { out(v); }
             #include_asm \"a.asm\"\nvoid main(void) { go(); }"
        ),
        ("a.asm", "go: jp there\n include \"b.asm\"\n"),
        ("b.asm", "there: jp from_c\n")
    ]);
    assert_eq!(run.values, [12]);
}

#[test]
fn dead_code_does_not_need_the_firmware() {
    assert_eq!(
        values(
            "#include <stdio.h>\n#define DEBUG 0\nvoid f(void) { if (DEBUG) puts(\"x\"); out(1); }",
            "out(2);"
        ),
        [2]
    );
    let run = run("#include <stdio.h>\n#define DEBUG 0
         u8 done; void f(void) { if (DEBUG) puts(\"x\"); done = 1; }
         void main(void) { __bare_metal { f(); } out(done); }");
    assert_eq!(run.values, [1]);
}

#[test]
fn types() {
    assert_eq!(
        values(
            "struct s { u8 a; u16 b; } v = {3, 4}; struct s *p = &v;
             u8 t[3]; extern u8 t[]; void target(void) {} extern void in_asm(void);",
            "out((t[0] == 0 ? p : 0)->b); out((t[0] ? (void *)0 : p)->a); out(sizeof t);"
        ),
        [4, 3, 3]
    );
}

#[test]
fn a_computed_table_may_have_addresses_of_the_assembly() {
    let run = run_files(&[
        (
            "main.c",
            "extern void out(unsigned value __reg(hl)) __at(0xBE00);
             extern const unsigned char data[]; extern void code(void);
             struct { const unsigned char *p; void (*f)(void); unsigned n; } t = {data + 1, code};
             __compile_time void f(void) { t.n = 5; t.p = t.p + 1; }
             #include_asm \"a.asm\"\nvoid main(void) { out(*t.p); t.f(); out(t.n); }"
        ),
        ("a.asm", "data: db 1,2,3\ncode: ld hl,9 : jp #be00\n")
    ]);
    assert_eq!(run.values, [3, 9, 5]);
}

#[test]
fn the_compiler_survives() {
    // quickly
    let mut e = "w".to_owned();
    for _ in 0..40 {
        e = format!("(({e}&1)^w)");
    }
    assert_eq!(
        values("u16 w = 3; u8 r;", &format!("r = {e}; out(r);")),
        [3]
    );
    // without a crash
    let message = error(&format!(
        "void main(void) {{ out({}1{}); }}",
        "(".repeat(20000),
        ")".repeat(20000)
    ));
    assert!(message.contains("nested"), "{message}");
    let message = error(
        "u8 f(u8 n) { u8 a[40000]; u8 b[40000]; a[n] = b[n] = n; return n ? f(n - 1) : a[0] + b[0]; }
         void main(void) { f(1); }"
    );
    assert!(message.contains("64 is the maximum"), "{message}");
}

#[test]
fn encodings() {
    let run = run_files(&[(
        "main.c",
        "\u{feff}extern void out(unsigned value __reg(hl)) __at(0xBE00);\nvoid main(void) { out(1); }"
    )]);
    assert_eq!(run.values, [1]);
}

#[test]
fn an_undefined_function_is_shown_in_c() {
    let message = error("extern void nowhere(void); void main(void) { nowhere(); }");
    assert!(
        message.contains("`nowhere` is used") && message.contains("test.c:"),
        "{message}"
    );
}

/// Build again in the same directory
fn build_in(dir: &camino::Utf8Path, output: &str, source: &str) -> Result<(), cpclib_cc::Error> {
    let input = dir.join("game.c");
    fs_err::write(&input, source).unwrap();
    cpclib_cc::build(
        &cpclib_cc::Options {
            inputs: vec![input],
            ..Default::default()
        },
        &dir.join(output)
    )
    .map(|_| ())
}

#[test]
fn the_files_of_the_user_are_kept() {
    let dir = camino_tempfile::tempdir().unwrap();
    let source = "extern void f(void);\n#include_asm \"game.asm\"\nvoid main(void) { f(); }";
    let asm = dir.path().join("game.asm");
    fs_err::write(&asm, "f: ret\n").unwrap();
    for output in ["game.sna", "game.asm"] {
        let error = build_in(dir.path(), output, source)
            .unwrap_err()
            .to_string();
        assert!(error.contains("game.asm exists"), "{error}");
    }
    assert_eq!(fs_err::read_to_string(&asm).unwrap(), "f: ret\n");
    build_in(dir.path(), "out.sna", source).unwrap();
    // ours can be written again
    build_in(dir.path(), "out.sna", source).unwrap();
}

#[test]
fn the_other_files_of_a_disc_are_kept() {
    let dir = camino_tempfile::tempdir().unwrap();
    let disc = dir.path().join("game.dsk");
    let files = || {
        let bytes = fs_err::read(&disc).unwrap();
        let has = |name: &[u8]| bytes.windows(name.len()).any(|w| w == name);
        (has(b"\0OTHER   BIN"), has(b"\0GAME    BIN"))
    };
    build_in(dir.path(), "other.dsk", "void main(void) { }").unwrap();
    fs_err::rename(dir.path().join("other.dsk"), &disc).unwrap();
    assert_eq!(files(), (true, false));
    for _ in 0..2 {
        build_in(dir.path(), "game.dsk", "void main(void) { }").unwrap();
        assert_eq!(files(), (true, true));
    }
    // what cannot be built does not lose what was there
    let before = fs_err::read(&disc).unwrap();
    build_in(
        dir.path(),
        "game.dsk",
        "void g(void); void main(void) { g(); }"
    )
    .unwrap_err();
    assert_eq!(fs_err::read(&disc).unwrap(), before);
}
