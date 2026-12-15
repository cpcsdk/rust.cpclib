; a crunched section inside a BANK section: it failed with "Sync issue with output address"
; (the crunched env reset the bank's page information, then wrote to the base memory's)
    org 0x8000
buf:
    ds 100

    BANK 0xc6
    org 0x4400
blk:
    LZX0
    rorg buf
a1:
    db 1, 2, 3, 4, 5, 6, 7, 8, 1, 2, 3, 4, 5, 6, 7, 8
    dw a1
    rend
    LZCLOSE
blk_end:
    assert a1 == buf
    assert blk_end - blk > 0
    assert blk_end - blk < 18

    BANK 0xc0
