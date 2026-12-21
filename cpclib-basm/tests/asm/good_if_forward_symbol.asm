; A symbol defined after an `if` that tests it: unknown in the first pass (the test false: no nop), known in the
; next (the nop is there). `target` moves by a byte, after `jp target` used it: one more pass must give the jump its
; final value (the code was `jp 3` with `target` 4).
	org 0
start
	if FLAG
		nop
	endif
	jp target
FLAG equ 1
target
	ret
	assert target == 4
