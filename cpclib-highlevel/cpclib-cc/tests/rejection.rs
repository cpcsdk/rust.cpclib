//! What is refused, and how it is said

mod common;
use common::error;

#[track_caller]
fn refused(source: &str, expected: &str) {
    let message = error(source);
    assert!(
        message.contains(expected),
        "`{expected}` is not in:\n{message}"
    );
}

#[test]
fn firmware_and_bare_metal() {
    // through a function that says nothing
    let source = "#include <stdio.h>
        void log(void) { puts(\"x\"); }
        void effect(void) { log(); }
        void main(void) { __bare_metal { effect(); } }";
    refused(
        source,
        "`effect` needs the firmware, which is not running here"
    );
    refused(source, "`log` calls `puts`");
    refused(source, "`puts` is `__firmware`");

    refused(
        "void raster(void) __bare { } void main(void) { raster(); }",
        "`raster` is `__bare`, and the firmware is running here"
    );
    refused(
        "#include <stdio.h>\nvoid main(void) __bare { puts(\"x\"); }",
        "`puts` needs the firmware"
    );
    refused(
        "#include <stdio.h>\nvoid p(void) { puts(\"x\"); } void (*f)(void) = p;
         void main(void) { __bare_metal { f(); } }",
        "`p` needs the firmware"
    );
    refused(
        "void inner(void) { __bare_metal { } } void main(void) { __bare_metal { inner(); } }",
        "saves the state of the firmware here"
    );
    refused(
        "void main(void) { __bare_metal { __bare_metal { } } }",
        "already yours"
    );
    for leave in ["return;", "goto out;", "break;", "continue;"] {
        refused(
            &format!("void main(void) {{ while (1) {{ __bare_metal {{ {leave} }} }} out: ; }}"),
            "`__bare_metal` block"
        );
    }
}

#[test]
fn unsupported() {
    for (source, expected) in [
        ("long x; void main(void) {}", "`long` is not supported"),
        ("float x; void main(void) {}", "floating-point"),
        ("void main(void) { out(1.5); }", "floating-point"),
        ("void main(void) { out(70000); }", "65535"),
        ("struct s { u8 a : 3; }; void main(void) {}", "bit-fields"),
        ("void f(u8 a, ...); void main(void) {}", "variadic"),
        (
            "struct s { u8 a; } x, y; void main(void) { x = y; }",
            "cannot be assigned yet"
        ),
        (
            "struct s { u8 a; }; void f(struct s x); void main(void) {}",
            "give its address"
        ),
        (
            "u16 f(u8 n) { u8 x; u8 *p = &x; return n ? f(n - 1) : *p; } void main(void) { f(1); }",
            "`f` is recursive"
        ),
        (
            "void g(u8 *p); void f(u8 n) { u8 t[3]; g(t); if (n) f(n - 1); } void g(u8 *p) {} \
             void main(void) { f(1); }",
            "`f` is recursive"
        )
    ] {
        refused(source, expected);
    }
}

#[test]
fn mistakes() {
    for (source, expected) in [
        ("void f(void) {}", "no function `main`"),
        ("void main(void) { x = 1; }", "`x` is not declared"),
        ("void main(void) { out(1) }", "`;` is expected"),
        (
            "void main(void) { out(1, 2); }",
            "1 argument(s) expected, not more"
        ),
        (
            "void main(void) { out(); }",
            "1 argument(s) expected, 0 given"
        ),
        (
            "void main(void) { u8 *p = 5; }",
            "`unsigned char *` is expected, not `int`"
        ),
        ("u8 x; u16 x; void main(void) {}", "another type"),
        ("void main(void) { 3 = 4; }", "cannot be modified"),
        ("void main(void) { break; }", "no loop"),
        ("void main(void) { goto there; }", "`there` does not exist"),
        (
            "u8 f(void) { return; } void main(void) {}",
            "has to be returned"
        ),
        (
            "u8 a[2] = {1, 2, 3}; void main(void) {}",
            "more values than the array"
        ),
        (
            "extern void f(u16 x __reg(a)); void main(void) {}",
            "size of the register"
        ),
        (
            "extern void f(u8 x __reg(l), u16 y __reg(hl)); void main(void) {}",
            "used by two arguments"
        ),
        ("#if 1\nvoid main(void) {}", "no `#endif`"),
        ("#include \"nowhere.h\"\n", "`nowhere.h` cannot be found"),
        ("#error stop here\n", "stop here"),
        ("u8 x = 1 / 0; void main(void) {}", "division by 0"),
        ("void main(void) { u8 é; }", "no meaning in C")
    ] {
        refused(source, expected);
    }
}

#[test]
fn compile_time() {
    for (source, expected) in [
        (
            "u8 t[4]; __compile_time void f(void) { for (u8 i = 0; i <= 4; i++) t[i] = i; }",
            "the byte 4 of `t` does not exist: it has 4"
        ),
        ("__compile_time void f(void) { for (;;) ; }", "does it end?"),
        (
            "__compile_time void f(void) { out(1); }",
            "cannot be run while compiling"
        ),
        (
            "__compile_time void f(void) { *(u8 *)0xC000 = 1; }",
            "address 0xC000"
        ),
        (
            "u8 r; __compile_time void f(void) { u8 x; r = x; }",
            "read before it has a value"
        ),
        (
            "u8 *p; __compile_time void f(void) { u8 x; p = &x; }",
            "does not exist any more"
        ),
        (
            "__compile_time void f(void) { __asm nop\n __endasm; }",
            "assembly cannot be run"
        ),
        (
            "u8 r; __compile_time void f(void) { r = 0; r = 1 / r; }",
            "division by 0"
        ),
        (
            "extern u8 t[]; __compile_time void f(void) { t[0] = 1; }",
            "`t` is not known while compiling"
        ),
        (
            "u8 g(u8 n) { return g(n + 1); } u8 r; __compile_time void f(void) { r = g(1); }",
            "too many nested calls"
        ),
        (
            "__compile_time u8 f(void) { return 1; }",
            "no argument and no result"
        )
    ] {
        refused(&format!("{source} void main(void) {{}}"), expected);
    }
}
