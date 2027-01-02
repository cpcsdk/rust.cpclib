; The player of Arkos Tracker 1 (V1.01), by Julien Nevo (Targhan / Arkos), as it is in Wunderbar,
; where what is sent to the sound chip is computed first and sent later. Without what
; this demo does not use.
;
; PLY_Init: DE is the music, at the address it has been exported for
; PLY_Play: one frame of the music
; PLY_SendRegisters_Real: send it to the sound chip, always in the same time

; where PLY_Play puts the registers of the sound chip
PLY_PSGRegistersArray: defs 15
PLY_PSGReg6 equ PLY_PSGRegistersArray + 6
PLY_PSGReg8 equ PLY_PSGRegistersArray + 7
PLY_PSGReg9 equ PLY_PSGRegistersArray + 9
PLY_PSGReg10 equ PLY_PSGRegistersArray + 11
PLY_PSGReg11 equ PLY_PSGRegistersArray + 12
PLY_PSGReg13 equ PLY_PSGRegistersArray + 14

; the place in the list of the patterns: the bit 0 of what is there says that it is the end
PLY_Position equ PLY_Linker_PT + 1

PLY_RetrigValue equ 0xfe
PLY_Play:
PLY_SpeedCpt:
    ld a,1
    dec a
    jp nz,PLY_SpeedEnd
PLY_HeightCpt:
    ld a,1
    dec a
    jr nz,PLY_HeightEnd
PLY_Linker_PT:
    ld hl,0
    ld a,(hl)
    inc hl
    rra
    jr nc,PLY_SongNotOver
    ld a,(hl)
    inc hl
    ld h,(hl)
    ld l,a
    ld a,(hl)
    inc hl
    rra
PLY_SongNotOver:
    rra
    jr nc,PLY_NoNewTransposition1
    ld de,PLY_Transposition1 + 1
    ldi
PLY_NoNewTransposition1:
    rra
    jr nc,PLY_NoNewTransposition2
    ld de,PLY_Transposition2 + 1
    ldi
PLY_NoNewTransposition2:
    rra
    jr nc,PLY_NoNewTransposition3
    ld de,PLY_Transposition3 + 1
    ldi
PLY_NoNewTransposition3:
    ld de,PLY_Track1_PT + 1
    ldi
    ldi
    ld de,PLY_Track2_PT + 1
    ldi
    ldi
    ld de,PLY_Track3_PT + 1
    ldi
    ldi
    rra
    jr nc,PLY_NoNewHeight
    ld de,PLY_Height + 1
    ldi
PLY_NoNewHeight:
PLY_NoNewSpecialTrack:
    ld (PLY_Linker_PT + 1),hl
    ld a,1
    ld (PLY_Track1_WaitCounter + 1),a
    ld (PLY_Track2_WaitCounter + 1),a
    ld (PLY_Track3_WaitCounter + 1),a
PLY_Height:
    ld a,1
PLY_HeightEnd:
    ld (PLY_HeightCpt + 1),a
PLY_Track1_WaitCounter:
    ld a,1
    dec a
    jr nz,PLY_Track1_NewInstrument_SetWait
PLY_Track1_PT:
    ld hl,0
    call PLY_ReadTrack
    ld (PLY_Track1_PT + 1),hl
    jr c,PLY_Track1_NewInstrument_SetWait
    ld a,d
    rra
    jr nc,PLY_Track1_SameVolume
    and %1111
    ld (PLY_Track1_Volume),a
PLY_Track1_SameVolume:
    rl d
    jr nc,PLY_Track1_NoNewPitch
    ld (PLY_Track1_PitchAdd + 1),ix
PLY_Track1_NoNewPitch:
    rl d
    jr nc,PLY_Track1_NoNoteGiven
    ld a,e
PLY_Transposition1:
    add 0
    ld (PLY_Track1_Note),a
    ld hl,0
    ld (PLY_Track1_Pitch + 1),hl
    rl d
    jr c,PLY_Track1_NewInstrument
PLY_Track1_SavePTInstrument:
    ld hl,0
    ld a,(PLY_Track1_InstrumentSpeed + 1)
    ld (PLY_Track1_InstrumentSpeedCpt + 1),a
    jr PLY_Track1_InstrumentResetPT
PLY_Track1_NewInstrument:
    ld l,b
    add hl,hl
PLY_Track1_InstrumentsTablePT:
    ld bc,0
    add hl,bc
    ld a,(hl)
    inc hl
    ld h,(hl)
    ld l,a
    ld a,(hl)
    inc hl
    ld (PLY_Track1_InstrumentSpeed + 1),a
    ld (PLY_Track1_InstrumentSpeedCpt + 1),a
    ld a,(hl)
    or a
    jr z,$+5
    ld (PLY_PSGReg13_Retrig + 1),a
    inc hl
    ld (PLY_Track1_SavePTInstrument + 1),hl
PLY_Track1_InstrumentResetPT:
    ld (PLY_Track1_Instrument + 1),hl
PLY_Track1_NoNoteGiven:
    ld a,1
PLY_Track1_NewInstrument_SetWait:
    ld (PLY_Track1_WaitCounter + 1),a
PLY_Track2_WaitCounter:
    ld a,1
    dec a
    jr nz,PLY_Track2_NewInstrument_SetWait
PLY_Track2_PT:
    ld hl,0
    call PLY_ReadTrack
    ld (PLY_Track2_PT + 1),hl
    jr c,PLY_Track2_NewInstrument_SetWait
    ld a,d
    rra
    jr nc,PLY_Track2_SameVolume
    and %1111
    ld (PLY_Track2_Volume),a
PLY_Track2_SameVolume:
    rl d
    jr nc,PLY_Track2_NoNewPitch
    ld (PLY_Track2_PitchAdd + 1),ix
PLY_Track2_NoNewPitch:
    rl d
    jr nc,PLY_Track2_NoNoteGiven
    ld a,e
PLY_Transposition2:
    add 0
    ld (PLY_Track2_Note),a
    ld hl,0
    ld (PLY_Track2_Pitch + 1),hl
    rl d
    jr c,PLY_Track2_NewInstrument
PLY_Track2_SavePTInstrument:
    ld hl,0
    ld a,(PLY_Track2_InstrumentSpeed + 1)
    ld (PLY_Track2_InstrumentSpeedCpt + 1),a
    jr PLY_Track2_InstrumentResetPT
PLY_Track2_NewInstrument:
    ld l,b
    add hl,hl
PLY_Track2_InstrumentsTablePT:
    ld bc,0
    add hl,bc
    ld a,(hl)
    inc hl
    ld h,(hl)
    ld l,a
    ld a,(hl)
    inc hl
    ld (PLY_Track2_InstrumentSpeed + 1),a
    ld (PLY_Track2_InstrumentSpeedCpt + 1),a
    ld a,(hl)
    or a
    jr z,$+5
    ld (PLY_PSGReg13_Retrig + 1),a
    inc hl
    ld (PLY_Track2_SavePTInstrument + 1),hl
PLY_Track2_InstrumentResetPT:
    ld (PLY_Track2_Instrument + 1),hl
PLY_Track2_NoNoteGiven:
    ld a,1
PLY_Track2_NewInstrument_SetWait:
    ld (PLY_Track2_WaitCounter + 1),a
PLY_Track3_WaitCounter:
    ld a,1
    dec a
    jr nz,PLY_Track3_NewInstrument_SetWait
PLY_Track3_PT:
    ld hl,0
    call PLY_ReadTrack
    ld (PLY_Track3_PT + 1),hl
    jr c,PLY_Track3_NewInstrument_SetWait
    ld a,d
    rra
    jr nc,PLY_Track3_SameVolume
    and %1111
    ld (PLY_Track3_Volume),a
PLY_Track3_SameVolume:
    rl d
    jr nc,PLY_Track3_NoNewPitch
    ld (PLY_Track3_PitchAdd + 1),ix
PLY_Track3_NoNewPitch:
    rl d
    jr nc,PLY_Track3_NoNoteGiven
    ld a,e
PLY_Transposition3:
    add 0
    ld (PLY_Track3_Note),a
    ld hl,0
    ld (PLY_Track3_Pitch + 1),hl
    rl d
    jr c,PLY_Track3_NewInstrument
PLY_Track3_SavePTInstrument:
    ld hl,0
    ld a,(PLY_Track3_InstrumentSpeed + 1)
    ld (PLY_Track3_InstrumentSpeedCpt + 1),a
    jr PLY_Track3_InstrumentResetPT
PLY_Track3_NewInstrument:
    ld l,b
    add hl,hl
PLY_Track3_InstrumentsTablePT:
    ld bc,0
    add hl,bc
    ld a,(hl)
    inc hl
    ld h,(hl)
    ld l,a
    ld a,(hl)
    inc hl
    ld (PLY_Track3_InstrumentSpeed + 1),a
    ld (PLY_Track3_InstrumentSpeedCpt + 1),a
    ld a,(hl)
    or a
    jr z,$+5
    ld (PLY_PSGReg13_Retrig + 1),a
    inc hl
    ld (PLY_Track3_SavePTInstrument + 1),hl
PLY_Track3_InstrumentResetPT:
    ld (PLY_Track3_Instrument + 1),hl
PLY_Track3_NoNoteGiven:
    ld a,1
PLY_Track3_NewInstrument_SetWait:
    ld (PLY_Track3_WaitCounter + 1),a
PLY_Speed:
    ld a,1
PLY_SpeedEnd:
    ld (PLY_SpeedCpt + 1),a
    ld iy,PLY_PSGRegistersArray + 4
PLY_Track3_Pitch:
    ld hl,0
PLY_Track3_PitchAdd:
    ld de,0
    add hl,de
    ld (PLY_Track3_Pitch + 1),hl
    sra h
    rr l
    sra h
    rr l
    ex de,hl
    exx
PLY_Track3_Volume equ $+2
PLY_Track3_Note equ $+1
    ld de,0
PLY_Track3_Instrument:
    ld hl,0
    call PLY_PlaySound
PLY_Track3_InstrumentSpeedCpt:
    ld a,1
    dec a
    jr nz,PLY_Track3_PlayNoForward
    ld (PLY_Track3_Instrument + 1),hl
PLY_Track3_InstrumentSpeed:
    ld a,6
PLY_Track3_PlayNoForward:
    ld (PLY_Track3_InstrumentSpeedCpt + 1),a
    ld a,ixl
    ex af,af'
    ld iy,PLY_PSGRegistersArray + 2
PLY_Track2_Pitch:
    ld hl,0
PLY_Track2_PitchAdd:
    ld de,0
    add hl,de
    ld (PLY_Track2_Pitch + 1),hl
    sra h
    rr l
    sra h
    rr l
    ex de,hl
    exx
PLY_Track2_Volume equ $+2
PLY_Track2_Note equ $+1
    ld de,0
PLY_Track2_Instrument:
    ld hl,0
    call PLY_PlaySound
PLY_Track2_InstrumentSpeedCpt:
    ld a,1
    dec a
    jr nz,PLY_Track2_PlayNoForward
    ld (PLY_Track2_Instrument + 1),hl
PLY_Track2_InstrumentSpeed:
    ld a,6
PLY_Track2_PlayNoForward:
    ld (PLY_Track2_InstrumentSpeedCpt + 1),a
    ex af,af'
    add a
    or ixl
    rla
    ex af,af'
    ld iy,PLY_PSGRegistersArray
PLY_Track1_Pitch:
    ld hl,0
PLY_Track1_PitchAdd:
    ld de,0
    add hl,de
    ld (PLY_Track1_Pitch + 1),hl
    sra h
    rr l
    sra h
    rr l
    ex de,hl
    exx
PLY_Track1_Volume equ $+2
PLY_Track1_Note equ $+1
    ld de,0
PLY_Track1_Instrument:
    ld hl,0
    call PLY_PlaySound
PLY_Track1_InstrumentSpeedCpt:
    ld a,1
    dec a
    jr nz,PLY_Track1_PlayNoForward
    ld (PLY_Track1_Instrument + 1),hl
PLY_Track1_InstrumentSpeed:
    ld a,6
PLY_Track1_PlayNoForward:
    ld (PLY_Track1_InstrumentSpeedCpt + 1),a
    ex af,af'
    or ixl
PLY_SendRegisters:
    ld (PLY_Reg7), a
    ret
PLY_SendRegisters_Real:
PLY_Reg7 equ $+1
    ld a, 0
    ld de,#c080
    ld b,#f6
    out (c),d
    exx
    ld hl,PLY_PSGRegistersArray
    ld e,#f6
    ld bc,#f401
    out (c),0
    ld b,e
    out (c),0
    dec b
    outi
    exx
    out (c),e
    out (c),d
    exx
    out (c),c
    ld b,e
    out (c),0
    dec b
    outi
    exx
    out (c),e
    out (c),d
    exx
    inc c
    out (c),c
    ld b,e
    out (c),0
    dec b
    outi
    exx
    out (c),e
    out (c),d
    exx
    inc c
    out (c),c
    ld b,e
    out (c),0
    dec b
    outi
    exx
    out (c),e
    out (c),d
    exx
    inc c
    out (c),c
    ld b,e
    out (c),0
    dec b
    outi
    exx
    out (c),e
    out (c),d
    exx
    inc c
    out (c),c
    ld b,e
    out (c),0
    dec b
    outi
    exx
    out (c),e
    out (c),d
    exx
    inc c
    out (c),c
    ld b,e
    out (c),0
    dec b
    outi
    exx
    out (c),e
    out (c),d
    exx
    inc c
    out (c),c
    ld b,e
    out (c),0
    dec b
    dec b
    out (c),a
    exx
    out (c),e
    out (c),d
    exx
    inc c
    out (c),c
    ld b,e
    out (c),0
    dec b
    outi
    exx
    out (c),e
    out (c),d
    exx
    inc c
    inc hl
    out (c),c
    ld b,e
    out (c),0
    dec b
    outi
    exx
    out (c),e
    out (c),d
    exx
    inc c
    inc hl
    out (c),c
    ld b,e
    out (c),0
    dec b
    outi
    exx
    out (c),e
    out (c),d
    exx
    inc c
    out (c),c
    ld b,e
    out (c),0
    dec b
    outi
    exx
    out (c),e
    out (c),d
    exx
    inc c
    out (c),c
    ld b,e
    out (c),0
    dec b
    outi
    exx
    out (c),e
    out (c),d
    exx
    inc c
PLY_PSGReg13_Code:
    ld a,(hl)
PLY_PSGReg13_Retrig:
    cp 255
    jr z,PLY_PSGReg13_NoRetrig
    ld (PLY_PSGReg13_Retrig + 1),a
    out (c),c
    ld b,e
    out (c),0
    dec b
    outi
    exx
    out (c),e
    out (c),d
    ret
PLY_PSGReg13_NoRetrig:
    ld b,6
    djnz $
    ds 2,0
    ret
PLY_PlaySound:
    ld b,(hl)
    inc hl
    rr b
    jp c,PLY_PS_Hard
    rr b
    jr c,PLY_PS_S_SecondByteNeeded
    ld a,b
    and %1111
    jr nz,PLY_PS_S_SoundOn
    ld (iy + 7),a
    ld ixl,%1001
    ret
PLY_PS_S_SoundOn:
    ld ixl,%1000
    sub d
    jr nc,$+3
    xor a
    ld (iy + 7),a
    rr b
    call PLY_PS_CalculateFrequency
    ld (iy + 0),l
    ld (iy + 1),h
    exx
    ret
PLY_PS_S_SecondByteNeeded:
    ld ixl,%1000
    ld c,(hl)
    inc hl
    ld a,c
    and %11111
    jr z,PLY_PS_S_SBN_NoNoise
    ld (PLY_PSGReg6),a
    ld ixl,%0000
PLY_PS_S_SBN_NoNoise:
    ld a,b
    and %1111
    sub d
    jr nc,$+3
    xor a
    ld (iy + 7),a
    bit 5,c
    jr nz,PLY_PS_S_SBN_Sound
    inc ixl
    ret
PLY_PS_S_SBN_Sound:
    rr b
    bit 6,c
    call PLY_PS_CalculateFrequency_TestManualFrequency
    ld (iy + 0),l
    ld (iy + 1),h
    exx
    ret
PLY_PS_Hard:
    rr b
    jr nc,PLY_PS_Hard_NoRetrig
    ld a,(PLY_Track1_InstrumentSpeedCpt + 1)
    ld c,a
    ld a,(PLY_Track1_InstrumentSpeed + 1)
    cp c
    jr nz,PLY_PS_Hard_NoRetrig
    ld a,PLY_RetrigValue
    ld (PLY_PSGReg13_Retrig + 1),a
PLY_PS_Hard_NoRetrig:
    bit 1,b
    jp nz,PLY_PS_Hard_LoopOrIndependent
    ld (iy + 7),16
    ld ixl,%1000
    ld c,(hl)
    inc hl
    ld a,c
    and %1111
    ld (PLY_PSGReg13),a
    bit 0,b
    jr z,PLY_PS_HardwareDependent
    bit 4-2,b
    call PLY_PS_CalculateFrequency_TestManualFrequency
    ld (iy + 0),l
    ld (iy + 1),h
    exx
    ld a,c
    rra
    rra
    and %11100
    ld (PLY_PS_SD_Shift + 1),a
    ld a,b
    exx
PLY_PS_SD_Shift:
    jr $+2
    srl h
    rr l
    srl h
    rr l
    srl h
    rr l
    srl h
    rr l
    srl h
    rr l
    srl h
    rr l
    srl h
    rr l
    jr nc,$+3
    inc hl
    bit 7-2,a
    jr z,PLY_PS_SD_NoHardwarePitch
    exx
    ld a,(hl)
    inc hl
    exx
    add l
    ld l,a
    exx
    ld a,(hl)
    inc hl
    exx
    adc h
    ld h,a
PLY_PS_SD_NoHardwarePitch:
    ld (PLY_PSGReg11),hl
    exx
PLY_PS_SD_Noise:
    bit 7,c
    ret z
    ld a,(hl)
    inc hl
    ld (PLY_PSGReg6),a
    ld ixl,%0000
    ret
PLY_PS_HardwareDependent:
    bit 4-2,b
    call PLY_PS_CalculateFrequency_TestManualFrequency
    ld (PLY_PSGReg11),hl
    exx
    ld a,c
    rra
    rra
    and %11100
    ld (PLY_PS_HD_Shift + 1),a
    ld a,b
    exx
PLY_PS_HD_Shift:
    jr $+2
    sla l
    rl h
    sla l
    rl h
    sla l
    rl h
    sla l
    rl h
    sla l
    rl h
    sla l
    rl h
    sla l
    rl h
    bit 7-2,a
    jr z,PLY_PS_HD_NoSoftwarePitch
    exx
    ld a,(hl)
    inc hl
    exx
    add l
    ld l,a
    exx
    ld a,(hl)
    inc hl
    exx
    adc h
    ld h,a
PLY_PS_HD_NoSoftwarePitch:
    ld (iy + 0),l
    ld (iy + 1),h
    exx
    jr PLY_PS_SD_Noise
PLY_PS_Hard_LoopOrIndependent:
    bit 0,b
    jr z,PLY_PS_Independent
    ld a,(hl)
    inc hl
    ld h,(hl)
    ld l,a
    jp PLY_PlaySound
PLY_PS_Independent:
    ld (iy + 7),16
    bit 7-2,b
    jr nz,PLY_PS_I_SoundOn
    ld ixl,%1001
    jr PLY_PS_I_SkipSoftwareFrequencyCalculation
PLY_PS_I_SoundOn:
    ld ixl,%1000
    ld ixh,e
    bit 4-2,b
    call PLY_PS_CalculateFrequency_TestManualFrequency
    ld (iy + 0),l
    ld (iy + 1),h
    exx
    ld e,ixh
PLY_PS_I_SkipSoftwareFrequencyCalculation:
    ld b,(hl)
    inc hl
    ld a,b
    and %1111
    ld (PLY_PSGReg13),a
    rr b
    rr b
    bit 4-2,b
    call PLY_PS_CalculateFrequency_TestManualFrequency
    ld (PLY_PSGReg11),hl
    exx
    bit 7-2,b
    ret z
    ld a,(hl)
    inc hl
    ld (PLY_PSGReg6),a
    ld a,ixl
    res 3,a
    ld ixl,a
    ret
PLY_PS_CalculateFrequency_TestManualFrequency:
    jr z,PLY_PS_CalculateFrequency
    ld a,(hl)
    inc hl
    exx
    add e
    ld l,a
    exx
    ld a,(hl)
    inc hl
    exx
    adc d
    ld h,a
    ret
PLY_PS_CalculateFrequency:
    bit 5-1,b
    jr z,PLY_PS_S_SoundOn_NoPitch
    ld a,(hl)
    inc hl
    exx
    add e
    ld e,a
    exx
    ld a,(hl)
    inc hl
    exx
    adc d
    ld d,a
    exx
PLY_PS_S_SoundOn_NoPitch:
    ld a,e
    bit 4-1,b
    jr z,PLY_PS_S_SoundOn_ArpeggioEnd
    add (hl)
    inc hl
    cp 144
    jr c,$+4
    ld a,143
PLY_PS_S_SoundOn_ArpeggioEnd:
    exx
    ld l,a
    ld h,0
    add hl,hl
    ld bc,PLY_FrequencyTable
    add hl,bc
    ld a,(hl)
    inc hl
    ld h,(hl)
    ld l,a
    add hl,de
    ret
PLY_ReadTrack:
    ld a,(hl)
    inc hl
    srl a
    jr c,PLY_ReadTrack_FullOptimisation
    sub 32
    jr c,PLY_ReadTrack_Wait
    jr z,PLY_ReadTrack_NoOptimisation_EscapeCode
    dec a
    ld e,a
PLY_ReadTrack_ReadParameters:
    ld a,(hl)
    ld d,a
    inc hl
    rla
    jr nc,PLY_ReadTrack_Pitch_End
    ld b,(hl)
    ld ixl,b
    inc hl
    ld b,(hl)
    ld ixh,b
    inc hl
PLY_ReadTrack_Pitch_End:
    rla
    rla
    ret nc
    ld b,(hl)
    inc hl
    or a
    ret
PLY_ReadTrack_NoOptimisation_EscapeCode:
    ld e,(hl)
    inc hl
    jr PLY_ReadTrack_ReadParameters
PLY_ReadTrack_FullOptimisation:
    ld d,%01000000
    sub 1
    ld e,a
    ret nc
    ld e,(hl)
    inc hl
    or a
    ret
PLY_ReadTrack_Wait:
    add 32
    ret
PLY_FrequencyTable:
    dw 3822,3608,3405,3214,3034,2863,2703,2551,2408,2273,2145,2025
    dw 1911,1804,1703,1607,1517,1432,1351,1276,1204,1136,1073,1012
    dw 956,902,851,804,758,716,676,638,602,568,536,506
    dw 478,451,426,402,379,358,338,319,301,284,268,253
    dw 239,225,213,201,190,179,169,159,150,142,134,127
    dw 119,113,106,100,95,89,84,80,75,71,67,63
    dw 60,56,53,50,47,45,42,40,38,36,34,32
    dw 30,28,27,25,24,22,21,20,19,18,17,16
    dw 15,14,13,13,12,11,11,10,9,9,8,8
    dw 7,7,7,6,6,6,5,5,5,4,4,4
    dw 4,4,3,3,3,3,3,2,2,2,2,2
    dw 2,2,2,2,1,1,1,1,1,1,1,1
PLY_Init:
    ld hl,9
    add hl,de
    ld de,PLY_Speed + 1
    ldi
    ld c,(hl)
    inc hl
    ld b,(hl)
    inc hl
    ld (PLY_Track1_InstrumentsTablePT + 1),hl
    ld (PLY_Track2_InstrumentsTablePT + 1),hl
    ld (PLY_Track3_InstrumentsTablePT + 1),hl
    add hl,bc
    ld de,PLY_Height + 1
    ldi
    ld de,PLY_Transposition1 + 1
    ldi
    ld de,PLY_Transposition2 + 1
    ldi
    ld de,PLY_Transposition3 + 1
    ldi
    inc hl
    inc hl
    ld (PLY_Linker_PT + 1),hl
    ld a,1
    ld (PLY_SpeedCpt + 1),a
    ld (PLY_HeightCpt + 1),a
    ld a,0xff
    ld (PLY_PSGReg13),a
    ld hl,(PLY_Track1_InstrumentsTablePT + 1)
    ld e,(hl)
    inc hl
    ld d,(hl)
    ex de,hl
    inc hl
    inc hl
    ld (PLY_Track1_Instrument + 1),hl
    ld (PLY_Track2_Instrument + 1),hl
    ld (PLY_Track3_Instrument + 1),hl
    ret
