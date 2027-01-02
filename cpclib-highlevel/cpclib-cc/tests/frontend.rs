//! Bugs found by a review of the front end, one test for each

mod common;
use camino_tempfile::tempdir;
use common::{PRELUDE, error, values, with_stack};
use cpclib_cc::{Options, build};

#[test]
fn an_argument_is_read_before_its_address_is_used() {
    // only the call itself takes the address
    assert_eq!(
        values(
            "u16 r; void set(u16 *p, u16 v) { *p = 5; r = v; }
             u16 get(u16 *p, u16 v) { *p = 6; return v; }
             u16 loop(u16 *p, u16 v) { u8 i; for (i = 0; i < 3; i++) *p += 1; return v; }",
            "u16 x = 1; set(&x, x); out(r); out(x);
             u16 y = 2; out(get(&y, y)); out(y);
             u16 z = 3; out(loop(&z, z)); out(z);"
        ),
        [1, 5, 2, 6, 3, 6]
    );
}

#[test]
fn an_argument_read_with_another_size() {
    assert_eq!(
        values(
            "volatile u16 w = 0x1234; volatile u8 b = 0x56;
             u8 high(u16 v) { return ((u8 *)&v)[1]; } u8 low(u16 v) { return *(u8 *)&v; }
             u16 wide(u8 v) { return *(u16 *)&v; } u8 after(u16 v) { return ((u8 *)&v)[2]; }",
            "u16 x = w; u8 y = b; out(high(x)); out(low(x)); out(high(0x789A));
             // what is beyond is not known, but it is not an error
             out(wide(y) & 255); out(wide(7) & 255); out(after(x) & 0); out(after(1) & 0);"
        ),
        [0x12, 0x34, 0x78, 0x56, 7, 0, 0]
    );
}

/// The assembly source of a program for a snapshot, that can have banks
fn assembly(source: &str) -> String {
    let source = format!("{PRELUDE}{source}");
    with_stack(move || {
        let dir = tempdir().unwrap();
        let input = dir.path().join("test.c");
        fs_err::write(&input, source).unwrap();
        let output = dir.path().join("test.asm");
        let options = Options {
            inputs: vec![input],
            org: 0x8000,
            ..Default::default()
        };
        build(&options, &output).unwrap_or_else(|e| panic!("{e}"));
        fs_err::read_to_string(output).unwrap()
    })
}

#[test]
fn a_bank_does_not_remove_itself() {
    let asm = assembly(
        "#include <cpc/hardware.h>
         __bank(0xC5) static u8 map[4] = {1, 2, 3, 4};
         static u8 half(u8 x) { return x >> 1; }
         static u8 read(u8 i) { u8 old = set_bank(0xC5); u8 v = map[i]; set_bank(old); return v; }
         __bank(0xC4) void draw(u8 x) { out(read(half(x))); }
         void main(void) { draw(2); }"
    );
    let (central, bank) = asm.split_once("bank #c4").expect("there is a bank");
    let (bank, _) = bank.split_once("bank #c5").expect("there are two banks");
    assert!(
        central.contains("call set_bank") && !bank.contains("call set_bank"),
        "{asm}"
    );
    // the other ones are still copied there
    assert!(!asm.contains("half:"), "{asm}");
}

#[test]
fn what_an_interrupt_shares_gets_no_variable() {
    let asm = assembly(
        "#include <cpc/hardware.h>
         extern u8 input(void);
         u8 g, h, t[10];
         static u8 choice(void) { if (g & 1) return h + 1; if (h & 2) return g; return 4; }
         void work(void) { t[g] = choice() + input(); }
         __interrupt void tick(void) { work(); }
         void main(void) { __bare_metal { set_interrupt(tick); work(); } }"
    );
    assert!(!asm.contains("work.__"), "{asm}");
}

#[test]
fn an_interrupt_does_not_change_the_arguments_of_a_routine() {
    let message = error(
        "#include <cpc/hardware.h>
         extern void line(u16 a, u16 b, u16 c, u16 d);
         __interrupt void tick(void) { line(1, 2, 3, 4); }
         void main(void) { __bare_metal { set_interrupt(tick); line(5, 6, 7, 8); } }"
    );
    assert!(
        message.contains("`line` is used by the interrupt"),
        "{message}"
    );
}

#[test]
fn constants_of_a_signed_byte() {
    assert_eq!(
        values(
            "enum { M = (i8)-1, N }; volatile i16 v = -1;
             u8 f(i16 x) { switch (x) { case (i8)-1: return 1; case 255: return 2; } return 3; }",
            "out(f(v)); v = 255; out(f(v)); out(M); out(N);"
        ),
        [1, 2, 0xFFFF, 0]
    );
}

#[test]
fn elements_that_are_given_twice() {
    assert_eq!(
        values(
            "u8 k; union { u8 *p; u8 b; struct { u8 l, h; } s; } v = {.p = &k, .b = 1}, w = {.p = &k, .s = {2, 3}};
             u16 g(void) { return 9; }",
            "out(v.s.l); out(w.s.l); out(w.s.h);
             u16 t[2] = {[0] = g(), [1] = 2, [0] = 1}; out(t[0]); u16 q[2] = {[0] = 1, [0] = g()}; out(q[0]);"
        ),
        [1, 2, 3, 1, 9]
    );
    let message = error("u8 t[] = {[65535] = 1}; void main(void) { }");
    assert!(message.contains("does not fit in the memory"), "{message}");
}

#[test]
fn declarations_in_a_function() {
    assert_eq!(
        values(
            "struct node { struct node *next; u8 v; };",
            "extern u16 later; extern u16 later; extern u8 table[]; out(later); out(table[1]);
             static struct node a = {&a, 3}; out(a.next->v);
             static u8 t[] = {1, 2, sizeof(a)}; out(sizeof t); out(t[2]);
             } u16 later = 8; u8 table[2] = {5, 6}; void other(void) {"
        ),
        [8, 6, 3, 3, 3]
    );
}
