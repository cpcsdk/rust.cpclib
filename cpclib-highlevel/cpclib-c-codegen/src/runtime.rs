//! The routines the generated code may need. Only those used are written.
//!
//! Those with a C name may be replaced by the user's: none needs another one of them.

use std::collections::BTreeSet;

use crate::machine::*;

#[derive(Clone, Copy, Debug)]
pub struct Routine {
    pub name: &'static str,
    pub needs: &'static [&'static str],
    /// Only for what is declared `__firmware`: the same name without it is another
    /// routine, that the user gives
    pub firmware: bool,
    pub source: &'static str
}

const ROUTINES: &[Routine] = &[
    Routine {
        name: "__rt_takeover",
        firmware: false,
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
        firmware: false,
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
        firmware: false,
        needs: &[],
        source: "\
; An interrupt does nothing but return. The ROMs are disconnected: the interrupts
; would be those of the lower one.
__rt_own_machine:
    di
    im 1
    exx
    ld a,c ; the mode and the ROMs the firmware has chosen
    exx
    or #0c
    ld b,#7f
    out (c),a
    ld hl,#c9fb
    ld (#0038),hl
    ei
    ret
"
    },
    Routine {
        name: "__rt_call_hl",
        firmware: false,
        needs: &[],
        source: "\
; calls what is at hl
__rt_call_hl:
    jp (hl)
"
    },
    Routine {
        name: "__rt_mul16",
        firmware: false,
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
        firmware: false,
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
        firmware: false,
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
        firmware: false,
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
        firmware: false,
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
        firmware: false,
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
        firmware: false,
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
        firmware: false,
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
        firmware: false,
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
        name: "__rt_mulu32",
        firmware: false,
        needs: &[],
        source: "\
; dehl = hl * de, without sign
__rt_mulu32:
    ld b,h
    ld c,l
    ld hl,0
    ld a,16
.loop:
    add hl,hl
    rl e
    rl d
    jr nc,.next
    add hl,bc
    jr nc,.next
    inc de
.next:
    dec a
    jr nz,.loop
    ret
"
    },
    Routine {
        name: "__rt_muls32",
        firmware: false,
        needs: &["__rt_mulu32"],
        source: "\
; dehl = hl * de, with their signs
__rt_muls32:
    push de
    push hl
    call __rt_mulu32
    pop bc
    ex (sp),hl
    ex de,hl
    ; a negative number has been taken for itself + 65536
    bit 7,d
    jr z,.first
    or a
    sbc hl,bc
.first:
    bit 7,b
    jr z,.second
    or a
    sbc hl,de
.second:
    ex de,hl
    pop hl
    ret
"
    },
    Routine {
        name: "__rt_mul32",
        firmware: false,
        needs: &["__rt_mulu32", "__rt_mul16"],
        source: "\
; dehl = dehl * bcix, whatever the signs
__rt_mul32:
    push hl
    push bc
    push ix
    pop hl
    call __rt_mul16 ; high * low
    pop de
    ex (sp),hl
    push hl
    call __rt_mul16 ; low * high
    pop de
    pop bc
    add hl,bc
    push hl
    push ix
    pop hl
    call __rt_mulu32 ; low * low
    pop bc
    ex de,hl
    add hl,bc
    ex de,hl
    ret
"
    },
    Routine {
        name: "__rt_neg32",
        firmware: false,
        needs: &[],
        source: "\
; dehl = -dehl
__rt_neg32:
    xor a
    sub l
    ld l,a
    ld a,0
    sbc a,h
    ld h,a
    ld a,0
    sbc a,e
    ld e,a
    ld a,0
    sbc a,d
    ld d,a
    ret
"
    },
    Routine {
        name: "__rt_divu32",
        firmware: false,
        needs: &[],
        source: "\
; dehl = dehl / bcix, bcix = dehl % bcix, without sign. No memory is used besides the
; stack, as an interrupt may divide too.
__rt_divu32:
    ld a,b
    or c
    jr nz,.big
    ; by 16 bits: the remainder has 16 bits too
    push hl
    ld b,d
    ld c,e
    ld hl,0
    push ix
    pop de
    call .word
    pop ix
    push bc
    push ix
    pop bc
    call .word
    push hl
    pop ix
    ld h,b
    ld l,c
    pop de
    ld bc,0
    ret
; bc = hlbc / de, hl = hlbc % de
.word:
    ld a,16
.word_loop:
    sla c
    rl b
    adc hl,hl
    jr c,.word_over
    sbc hl,de
    jr nc,.word_one
    add hl,de
    jr .word_next
.word_over:
    or a
    sbc hl,de
.word_one:
    inc c
.word_next:
    dec a
    jr nz,.word_loop
    ret
; the quotient has 16 bits. The remainder is in dehl, and bc has the bits of the
; number that are still to read, then those of the quotient.
.big:
    push bc
    push ix
    ld ix,0
    add ix,sp
    ld b,h
    ld c,l
    ex de,hl
    ld de,0
    ld a,16
.loop:
    push af
    sla c
    rl b
    adc hl,hl
    ex de,hl
    adc hl,hl
    ex de,hl
    jr c,.sub
    ld a,l
    sub (ix+0)
    ld a,h
    sbc a,(ix+1)
    ld a,e
    sbc a,(ix+2)
    ld a,d
    sbc a,(ix+3)
    jr c,.next
.sub:
    ld a,l
    sub (ix+0)
    ld l,a
    ld a,h
    sbc a,(ix+1)
    ld h,a
    ld a,e
    sbc a,(ix+2)
    ld e,a
    ld a,d
    sbc a,(ix+3)
    ld d,a
    inc c
.next:
    pop af
    dec a
    jr nz,.loop
    pop ix
    pop ix
    push hl
    pop ix
    ld h,b
    ld l,c
    ld b,d
    ld c,e
    ld de,0
    ret
"
    },
    Routine {
        name: "__rt_divs32",
        firmware: false,
        needs: &["__rt_divu32", "__rt_neg32"],
        source: "\
; dehl = dehl / bcix, bcix = dehl % bcix, the remainder having the sign of dehl
__rt_divs32:
    ld a,d
    push af
    xor b
    push af
    bit 7,d
    call nz,__rt_neg32
    bit 7,b
    call nz,.neg_second
    call __rt_divu32
    pop af
    or a
    call m,__rt_neg32
    pop af
    or a
    ret p
.neg_second:
    push de
    push hl
    push ix
    pop hl
    ld d,b
    ld e,c
    call __rt_neg32
    ld b,d
    ld c,e
    push hl
    pop ix
    pop hl
    pop de
    ret
"
    },
    Routine {
        name: "__rt_shl32",
        firmware: false,
        needs: &[],
        source: "\
; dehl = dehl << a
__rt_shl32:
    or a
    ret z
    ld b,a
.loop:
    add hl,hl
    rl e
    rl d
    djnz .loop
    ret
"
    },
    Routine {
        name: "__rt_shru32",
        firmware: false,
        needs: &[],
        source: "\
; dehl = dehl >> a, without sign
__rt_shru32:
    or a
    ret z
    ld b,a
.loop:
    srl d
    rr e
    rr h
    rr l
    djnz .loop
    ret
"
    },
    Routine {
        name: "__rt_shrs32",
        firmware: false,
        needs: &[],
        source: "\
; dehl = dehl >> a, with its sign
__rt_shrs32:
    or a
    ret z
    ld b,a
.loop:
    sra d
    rr e
    rr h
    rr l
    djnz .loop
    ret
"
    },
    Routine {
        name: "__rt_putchar",
        firmware: true,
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
        firmware: true,
        needs: &["__rt_putchar"],
        source: "putchar equ __rt_putchar\n"
    },
    Routine {
        name: "puts",
        firmware: true,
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
        name: "set_interrupt",
        firmware: false,
        needs: &[],
        source: "\
; hl = what the interrupts call, or 0 when they have nothing to do
set_interrupt:
    di
    ld a,h
    or l
    jr nz,.handler
    ld hl,#c9fb
    ld (#0038),hl
    ei
    ret
.handler:
    ld a,#c3
    ld (#0038),a
    ld (#0039),hl
    ei
    ret
"
    },
    Routine {
        name: "wait_interrupt",
        firmware: false,
        needs: &[],
        source: "\
wait_interrupt:
    halt
    ret
"
    },
    Routine {
        name: "disable_interrupts",
        firmware: false,
        needs: &[],
        source: "\
disable_interrupts:
    di
    ret
"
    },
    Routine {
        name: "enable_interrupts",
        firmware: false,
        needs: &[],
        source: "\
enable_interrupts:
    ei
    ret
"
    },
    Routine {
        name: "__rt_set_bank",
        firmware: false,
        needs: &[],
        source: "\
; connects the bank a to #4000-#7fff. a = the previous one
__rt_set_bank:
    ld c,a
    ld a,(__rt_bank)
    push af
    ld a,c
    ld (__rt_bank),a
    ld b,#7f
    out (c),c
    pop af
    ret
__rt_bank: db #c0
"
    },
    Routine {
        name: "set_bank",
        firmware: false,
        needs: &["__rt_set_bank"],
        source: "set_bank equ __rt_set_bank\n"
    },
    Routine {
        name: "__rt_amsdos",
        firmware: true,
        needs: &[],
        source: "\
; A program started by RUN\" does not have AMSDOS any more, and the routines for the
; files are those of the tape: initialise it, and stay on the same drive
__rt_amsdos:
    ld a,(#bc77) ; CAS_IN_OPEN
    cp #df ; rst 3: it is in a ROM
    ret z
    ld hl,(#be7d)
    ld a,(hl)
    push af
    ld c,7
    ld de,#0040
    ld hl,#abff
    call #bcce ; KL_INIT_BACK
    pop bc
    ld a,(#bc77)
    cp #df
    ret nz
    ld a,b
    cp 2
    ret nc
    ld hl,(#be7d)
    ld (hl),a
    ret
"
    },
    Routine {
        name: "__rt_file_name",
        firmware: true,
        needs: &["__rt_amsdos"],
        source: "\
; hl = a name that ends by 0, b = its length
__rt_file_name:
    push hl
    call __rt_amsdos
    pop hl
    push hl
    ld b,#ff
.loop:
    ld a,(hl)
    inc hl
    inc b
    or a
    jr nz,.loop
    pop hl
    ret
"
    },
    Routine {
        name: "__rt_load",
        firmware: true,
        needs: &["__rt_file_name"],
        source: "\
; the file hl goes to de. hl = its size, or 0 when it cannot be read
__rt_load:
    push de
    call __rt_file_name
    pop de
    push de
    call #bc77 ; CAS_IN_OPEN
    pop hl
    jr nc,.failed
    cp #16 ; no header: its size is not known
    jr z,.failed
    push bc
    call #bc83 ; CAS_IN_DIRECT
    pop hl
    jr nc,.failed
    push hl
    call #bc7a ; CAS_IN_CLOSE
    pop hl
    ret
.failed:
    call #bc7d ; CAS_IN_ABANDON
    ld hl,0
    ret
"
    },
    Routine {
        name: "load_file",
        firmware: true,
        needs: &["__rt_load"],
        source: "load_file equ __rt_load\n"
    },
    Routine {
        name: "save_file",
        firmware: true,
        needs: &["__rt_file_name"],
        source: "\
; bc bytes from de go to the file hl. a = 1, or 0 when it is not possible
save_file:
    push bc
    push de
    call __rt_file_name
    pop de
    push de
    call #bc8c ; CAS_OUT_OPEN
    pop hl
    pop de
    jr nc,.failed
    ld bc,0
    ld a,2 ; binary
    call #bc98 ; CAS_OUT_DIRECT
    jr nc,.failed
    call #bc8f ; CAS_OUT_CLOSE
    jr nc,.failed
    ld a,1
    ret
.failed:
    call #bc92 ; CAS_OUT_ABANDON
    xor a
    ret
"
    },
    Routine {
        name: "__rt_missing",
        firmware: true,
        needs: &["__rt_putchar"],
        source: "\
; a file of the program cannot be read
__rt_missing:
    ld hl,.text
.loop:
    ld a,(hl)
    inc hl
    or a
    jr z,$
    push hl
    call __rt_putchar
    pop hl
    jr .loop
.text: db \"A file of this program is missing\", 0
"
    },
    Routine {
        name: "wait_vsync",
        firmware: false,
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
        name: "set_ink",
        firmware: false,
        needs: &[],
        source: "\
; the pen c receives the colour a
set_ink:
    ld b,#7f
    out (c),c
    out (c),a
    ret
"
    },
    Routine {
        name: "gate_array",
        firmware: false,
        needs: &[],
        source: "\
; the Gate Array receives a
gate_array:
    ld b,#7f
    out (c),a
    ret
"
    },
    Routine {
        name: "set_background",
        firmware: false,
        needs: &[],
        source: "\
; the border and the pen 0 receive the colour a
set_background:
    ld bc,#7f10
    out (c),c
    out (c),a
    ld c,0
    out (c),c
    out (c),a
    ret
"
    },
    Routine {
        name: "set_mode",
        firmware: false,
        needs: &[],
        source: "\
; the mode a, without the ROMs
set_mode:
    or #8c
    ld b,#7f
    out (c),a
    ret
"
    },
    Routine {
        name: "write_crtc",
        firmware: false,
        needs: &[],
        source: "\
; the register c of the CRTC receives a
write_crtc:
    ld b,#bc
    out (c),c
    inc b
    out (c),a
    ret
"
    },
    Routine {
        name: "write_psg",
        firmware: false,
        needs: &[],
        source: "\
; the register c of the sound chip receives a
write_psg:
    ld b,#f4
    out (c),c
    ld bc,#f6c0
    out (c),c
    ld bc,#f600
    out (c),c
    ld b,#f4
    out (c),a
    ld bc,#f680
    out (c),c
    ld bc,#f600
    out (c),c
    ret
"
    },
    Routine {
        name: "memcpy",
        firmware: false,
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
        name: "fast_copy",
        firmware: false,
        needs: &[],
        source: "\
; bc bytes from de to hl, when their number is not known
fast_copy:
    ld a,b
    or c
    ret z
    ex de,hl
    ldir
    ret
"
    },
    Routine {
        name: "memset",
        firmware: false,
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

/// What the routines called by the generated code read, and modify
pub(crate) fn registers(name: &str) -> (Regs, Regs) {
    match name {
        "__rt_mul16" => (H | L | D | E, A | B | C | H | L | FLAGS),
        "__rt_mul8" => (A | C, A | B | C | E | FLAGS),
        "__rt_divu16" | "__rt_divs16" => (H | L | D | E, A | B | C | D | E | H | L | FLAGS),
        "__rt_divu8" => (A | C, A | B | E | FLAGS),
        "__rt_mulu32" | "__rt_muls32" => (H | L | D | E, A | B | C | D | E | H | L | FLAGS),
        "__rt_mul32" => {
            (
                B | C | D | E | H | L | IX,
                A | B | C | D | E | H | L | FLAGS
            )
        },
        "__rt_divu32" | "__rt_divs32" => {
            (
                B | C | D | E | H | L | IX,
                A | B | C | D | E | H | L | IX | FLAGS
            )
        },
        "__rt_neg32" => (D | E | H | L, A | D | E | H | L | FLAGS),
        "__rt_shl32" | "__rt_shru32" | "__rt_shrs32" => {
            (A | D | E | H | L, B | D | E | H | L | FLAGS)
        },
        "__rt_shl16" | "__rt_shru16" | "__rt_shrs16" => (A | H | L, B | H | L | FLAGS),
        _ => (0, ALL)
    }
}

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
