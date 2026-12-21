; A macro argument starting with a directive name followed by '_' (here DS_)
; must not be parsed as that directive.
	org 0x4000
	macro SEND code, reg16
		ld a, {code}
		out (c), {reg16}.low
		out (c), {reg16}.high
	endm
DS_SOME_CODE equ 2
	SEND DS_SOME_CODE, HL
; Parenthesized call whose last argument is a register
	SEND(DS_SOME_CODE, HL)
	SEND(2,HL)
