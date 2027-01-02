//! Bugs found by a review of the front end, one test for each

mod common;
use common::values;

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
