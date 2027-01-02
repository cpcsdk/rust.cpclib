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
