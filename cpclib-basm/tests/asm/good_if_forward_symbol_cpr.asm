; The same in a cartridge: its pages kept the delayed commands of every pass, so the `assert` of the pass where
; `target` was 3 failed in the end (and every `print` was repeated).
	buildcpr
	bank 0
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
	assert memory(2) == 4
