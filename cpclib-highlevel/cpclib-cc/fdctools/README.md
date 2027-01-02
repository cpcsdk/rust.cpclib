# Files without the firmware

`loader.c` gives the `load_file` of `<cpc/files.h>` over FDC Tools 1.2, of Targhan/Arkos.
A program that loads its files with AMSDOS does not change, only its build does:

```sh
cpcc game.c -o game.dsk                                         # with AMSDOS
cpcc -D OWN_LOADER game.c fdctools/loader.c -o game.dsk         # with FDC Tools
```

`load_file` is still called while the firmware runs: it takes the machine, loads, and
gives it back. In a `__bare_metal` block, include `loader.h` and call `arkos_load_file`,
then `arkos_stop` after the last file. There is no `save_file`: FDC Tools only read.

The drive is always A, and the files need their AMSDOS header, as with AMSDOS.

## Origin

`original/` holds `Readme.txt`, `ReadAmsdos.asm` and `ReadSectors.asm` of
[FDCToolsV1_2.zip](http://www.julien-nevo.com/arkos/wp-content/uploads/FDCToolsV1_2.zip),
by Targhan/Arkos, without any modification. The archive says nothing of a license: these
files are theirs, not under the one of this repository, and are not in the crate that is
published. `ReadSectors.asm` is not used by `loader.c`.
