;; DevCart restore stub.
;;
;; The card serves this 16 KB page over &0000-&3FFF (ROMDIS or RAMDIS) when it resets the CPC to
;; restore a snapshot: the Z80 starts here after the reset. The card fills two tables before the
;; reset, at fixed places of this page:
;;  - PAGES: one entry per 16 KB block of the snapshot's memory (RAM configuration to select,
;;    high byte of the destination, card page that holds the data), ended by a 0;
;;  - HEADER: the 256 bytes of the snapshot's header (registers and hardware state, the SNA
;;    offsets).
;; and patches the three last instructions (EXIT_SP, EXIT_EI, EXIT_JP) with the snapshot's SP,
;; interrupt state and PC.
;;
;; The stub never writes to RAM other than the blocks it restores and never uses the stack: the
;; POPs read the header from this page. The card's data window shows the card page selected by
;; a write to PORT_PAGE over &C000-&FFFF while it is on (PORT_CTRL bit 0). The card switches the
;; page and the window off by itself at the first opcode fetch after the one at EXIT_JP.

PORT_PAGE equ &fbd0
PORT_CTRL equ &fbd1

PAGES     equ &3000
HEADER    equ &3100
EXIT_SP   equ &3fec
EXIT_EI   equ &3fef
EXIT_JP   equ &3ff0

	org &0000
	di
	jp start

	org &0100
start
	;; the data window on
	ld bc,PORT_CTRL
	ld a,1
	out (c),a

	;; the memory blocks
	ld ix,PAGES
next_block
	ld a,(ix+0)
	or a
	jr z,blocks_done
	ld b,&7f			; the RAM configuration that maps the block
	out (c),a
	ld bc,PORT_PAGE			; the card page that holds it
	ld a,(ix+2)
	out (c),a
	ld d,(ix+1)			; its destination
	ld e,0
	ld hl,&c000
	ld bc,&4000
	ldir
	ld bc,3
	add ix,bc
	jr next_block
blocks_done

	;; the PSG, through the PPI (port A out, port C out)
	ld bc,&f782
	out (c),c
	ld hl,HEADER+&5b
	ld e,0
next_psg
	ld b,&f4			; the register number
	out (c),e
	ld b,&f6			; select it
	ld a,&c0
	out (c),a
	xor a
	out (c),a
	ld b,&f4			; its value
	ld a,(hl)
	out (c),a
	ld b,&f6			; write it
	ld a,&80
	out (c),a
	xor a
	out (c),a
	inc hl
	inc e
	ld a,e
	cp 16
	jr nz,next_psg
	ld b,&f4			; the selected register
	ld a,(HEADER+&5a)
	out (c),a
	ld b,&f6
	ld a,&c0
	out (c),a
	xor a
	out (c),a

	;; the CRTC
	ld hl,HEADER+&43
	ld e,0
next_crtc
	ld b,&bc
	out (c),e
	ld b,&bd
	ld a,(hl)
	out (c),a
	inc hl
	inc e
	ld a,e
	cp 18
	jr nz,next_crtc
	ld b,&bc
	ld a,(HEADER+&42)
	out (c),a

	;; the Gate Array: the 17 inks, the selected pen, the screen mode and ROMs, the RAM
	ld hl,HEADER+&2f
	ld e,0
	ld b,&7f
next_ink
	out (c),e
	ld a,(hl)
	and &1f
	or &40
	out (c),a
	inc hl
	inc e
	ld a,e
	cp 17
	jr nz,next_ink
	ld a,(HEADER+&2e)
	and &1f
	out (c),a
	ld a,(HEADER+&40)
	and &0f
	or &80
	out (c),a
	ld a,(HEADER+&41)
	and &3f
	or &c0
	out (c),a

	;; the upper ROM selected
	ld bc,&df00
	ld a,(HEADER+&55)
	out (c),a

	;; the PPI: its mode, then ports A and C
	ld bc,&f700
	ld a,(HEADER+&59)
	or &80
	out (c),a
	ld b,&f4
	ld a,(HEADER+&56)
	out (c),a
	ld b,&f6
	ld a,(HEADER+&58)
	out (c),a

	;; the Z80: interrupt mode, I, R
	ld a,(HEADER+&25)
	cp 2
	jr z,mode2
	cp 1
	jr z,mode1
	im 0
	jr mode_done
mode1
	im 1
	jr mode_done
mode2
	im 2
mode_done
	ld a,(HEADER+&1a)
	ld i,a
	ld a,(HEADER+&19)
	ld r,a

	;; the registers, popped from the header (the shadow ones first)
	ld sp,HEADER+&26
	pop af
	pop bc
	pop de
	pop hl
	exx
	ex af,af'
	ld sp,HEADER+&1d
	pop ix
	pop iy
	ld sp,HEADER+&11
	pop af
	pop bc
	pop de
	pop hl
	jp EXIT_SP

	;; patched by the card: SP, EI or NOP, PC
	org EXIT_SP
	ld sp,&0000
	nop
	jp &0000
