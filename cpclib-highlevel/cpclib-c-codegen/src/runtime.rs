//! The routines the generated code may need. Only those used are written.
//!
//! Those with a C name may be replaced by the user's: none needs another one of them.

use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug)]
pub struct Routine {
    pub name: &'static str,
    pub needs: &'static [&'static str],
    pub source: &'static str
}

const ROUTINES: &[Routine] = &[
    Routine {
        name: "__rt_takeover",
        needs: &["__rt_own_machine"],
        source: "\
; Takes the machine from the firmware. What it cannot live without is kept: its
; interrupt vector, and the registers its interrupt code finds in AF' and BC'.
__rt_takeover:
    di
    ld hl,(#0038)
    ld (__rt_fw_vector),hl
    ld a,(#003a)
    ld (__rt_fw_vector+2),a
    exx
    ld (__rt_fw_bc),bc
    exx
    ex af,af'
    push af
    ex af,af'
    pop hl
    ld (__rt_fw_af),hl
    jp __rt_own_machine
__rt_fw_vector: defs 3
__rt_fw_bc: defs 2
__rt_fw_af: defs 2
"
    },
    Routine {
        name: "__rt_release",
        needs: &["__rt_takeover"],
        source: "\
; Gives the machine back to the firmware
__rt_release:
    di
    ld hl,(__rt_fw_vector)
    ld (#0038),hl
    ld a,(__rt_fw_vector+2)
    ld (#003a),a
    ld hl,(__rt_fw_af)
    push hl
    ex af,af'
    pop af
    ex af,af'
    exx
    ld bc,(__rt_fw_bc)
    out (c),c ; the mode and the ROMs the firmware has chosen
    exx
    im 1
    ei
    ret
"
    },
    Routine {
        name: "__rt_own_machine",
        needs: &[],
        source: "\
; An interrupt does nothing but return
__rt_own_machine:
    di
    im 1
    ld hl,#c9fb
    ld (#0038),hl
    ei
    ret
"
    },
    Routine {
        name: "__rt_mul16",
        needs: &[],
        source: "\
; hl = hl * de, whatever the signs
__rt_mul16:
    ld b,h
    ld c,l
    ld hl,0
    ld a,16
.loop:
    add hl,hl
    sla c
    rl b
    jr nc,.next
    add hl,de
.next:
    dec a
    jr nz,.loop
    ret
"
    },
    Routine {
        name: "__rt_mul8",
        needs: &[],
        source: "\
; a = a * c
__rt_mul8:
    ld e,a
    xor a
    ld b,8
.loop:
    add a,a
    sla c
    jr nc,.next
    add a,e
.next:
    djnz .loop
    ret
"
    },
    Routine {
        name: "__rt_divu16",
        needs: &[],
        source: "\
; hl = hl / de, de = hl % de
__rt_divu16:
    ld b,h
    ld c,l
    ld hl,0
    ld a,16
.loop:
    sla c
    rl b
    adc hl,hl
    jr c,.over
    sbc hl,de
    jr nc,.one
    add hl,de
    jr .next
.over:
    or a
    sbc hl,de
.one:
    inc c
.next:
    dec a
    jr nz,.loop
    ex de,hl
    ld h,b
    ld l,c
    ret
"
    },
    Routine {
        name: "__rt_divs16",
        needs: &["__rt_divu16", "__rt_neg16"],
        source: "\
; hl = hl / de, de = hl % de, the remainder having the sign of hl
__rt_divs16:
    ld a,h
    push af
    xor d
    push af
    bit 7,h
    call nz,__rt_neg16
    ex de,hl
    bit 7,h
    call nz,__rt_neg16
    ex de,hl
    call __rt_divu16
    pop af
    add a,a
    call c,__rt_neg16
    pop af
    add a,a
    ret nc
    ex de,hl
    call __rt_neg16
    ex de,hl
    ret
"
    },
    Routine {
        name: "__rt_neg16",
        needs: &[],
        source: "\
; hl = -hl
__rt_neg16:
    xor a
    sub l
    ld l,a
    sbc a,a
    sub h
    ld h,a
    ret
"
    },
    Routine {
        name: "__rt_divu8",
        needs: &[],
        source: "\
; a = a / c, b = a % c
__rt_divu8:
    ld e,a
    xor a
    ld b,8
.loop:
    sla e
    rla
    jr c,.over
    cp c
    jr c,.next
.over:
    sub c
    inc e
.next:
    djnz .loop
    ld b,a
    ld a,e
    ret
"
    },
    Routine {
        name: "__rt_shl16",
        needs: &[],
        source: "\
; hl = hl << a
__rt_shl16:
    or a
    ret z
    ld b,a
.loop:
    add hl,hl
    djnz .loop
    ret
"
    },
    Routine {
        name: "__rt_shru16",
        needs: &[],
        source: "\
; hl = hl >> a, without sign
__rt_shru16:
    or a
    ret z
    ld b,a
.loop:
    srl h
    rr l
    djnz .loop
    ret
"
    },
    Routine {
        name: "__rt_shrs16",
        needs: &[],
        source: "\
; hl = hl >> a, with its sign
__rt_shrs16:
    or a
    ret z
    ld b,a
.loop:
    sra h
    rr l
    djnz .loop
    ret
"
    },
    Routine {
        name: "__rt_putchar",
        needs: &[],
        source: "\
; a = the character, also returned in hl
__rt_putchar:
    ld l,a
    ld h,0
    cp 10
    jp nz,#bb5a ; TXT_OUTPUT
    ld a,13
    call #bb5a ; TXT_OUTPUT
    ld a,10
    jp #bb5a ; TXT_OUTPUT
"
    },
    Routine {
        name: "putchar",
        needs: &["__rt_putchar"],
        source: "putchar equ __rt_putchar\n"
    },
    Routine {
        name: "puts",
        needs: &["__rt_putchar"],
        source: "\
; hl = a string that ends by 0
puts:
    ld a,(hl)
    or a
    jr z,.end_of_line
    inc hl
    push hl
    call __rt_putchar
    pop hl
    jr puts
.end_of_line:
    ld a,10
    jp __rt_putchar
"
    },
    Routine {
        name: "wait_vsync",
        needs: &[],
        source: "\
; waits for the next vertical synchronisation, with or without the firmware
wait_vsync:
    ld b,#f5
.in_vsync:
    in a,(c)
    rra
    jr c,.in_vsync
.wait:
    in a,(c)
    rra
    jr nc,.wait
    ret
"
    },
    Routine {
        name: "memcpy",
        needs: &[],
        source: "\
; bc bytes from de to hl
memcpy:
    ld a,b
    or c
    ret z
    push hl
    ex de,hl
    ldir
    pop hl
    ret
"
    },
    Routine {
        name: "memset",
        needs: &[],
        source: "\
; bc bytes at hl receive a
memset:
    ld e,a
    ld a,b
    or c
    ret z
    push hl
    ld (hl),e
    ld d,h
    ld e,l
    inc de
    dec bc
    ld a,b
    or c
    jr z,.done
    ldir
.done:
    pop hl
    ret
"
    }
];

pub fn get(name: &str) -> Option<&'static Routine> {
    ROUTINES.iter().find(|r| r.name == name)
}

/// These routines, and those they need
pub(crate) fn source(names: &BTreeSet<&'static str>) -> String {
    let mut all = names.clone();
    let mut queue: Vec<_> = names.iter().copied().collect();
    while let Some(name) = queue.pop() {
        for need in get(name).expect("a known routine").needs {
            if all.insert(need) {
                queue.push(need);
            }
        }
    }
    all.iter().map(|name| get(name).unwrap().source).collect()
}
