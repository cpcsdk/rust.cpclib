; countnops_max(label1, label2): as countnops, conditional instructions counted as taken
	org 0x4000

start_plain
	ld a, b
	push bc
	pop bc
end_plain

start_cond
	jr z, start_cond
	ret nc
	djnz start_cond
	call z, start_plain
	jp z, start_plain
	adc a, d
	adc a, 5
end_cond

	assert countnops_max(start_plain, end_plain) == countnops(start_plain, end_plain)
	assert countnops(start_cond, end_cond) == 2 + 2 + 3 + 3 + 3 + 1 + 2
	assert countnops_max(start_cond, end_cond) == 3 + 4 + 4 + 5 + 3 + 1 + 2
