; Written by hand, in plain BASM. Nothing here knows about C.

; Changes the colour of the border.
; a = hardware ink. bc is modified. 11 nops, `ret` excluded.
set_border:
    ld bc,#7f10
    out (c),c
    out (c),a
.end
    ret

; One frame of colour bars. hl = table of inks, b = number of bars
raster_bars:
    ld d,b
    call wait_vsync
    ld b,0
.top
    djnz .top
.bar
    ld a,(hl)
    or #40
    inc hl
    call set_border
    ld b,120
.wait
    djnz .wait
    dec d
    jr nz,.bar
    ld a,#54 ; black
    jp set_border
