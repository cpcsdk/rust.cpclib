# CRO CLI Command Line Reference

Numbers are written as everywhere in the toolchain: `16`, `0x10`, `&10`, `#10`, `%10000`.

## info

```bash
crocli info set.cro
```

Shows each group, its ROMs, and what is wrong in them: two ROMs in the same page of a cartridge, two high ROMs of the same number, an empty ROM...

## add

Adds files to a CRO, made when it does not exist.

```bash
crocli add set.cro basic.rom utopia.rom --kind high --logical 5 --group 1
```

- A `.cpr` file becomes a group of bankable ROMs; the groups of a `.cro` file are added as they are. They take the first number free when theirs is taken, or the one of `--group`.
- Any other file is a ROM, without or with its AMSDOS header, added to the group `--group` (0 unless told). A file longer than 16 KB is cut in ROMs of 16 KB.

| Option | Meaning |
|---|---|
| `--group` | The number of the group |
| `--kind` | What the ROM files are: `low`, `high`, `bankable` (the default) or `mf2` |
| `--logical` | The number the CPC selects the first ROM file by; the next ones follow |
| `--page` | The page of the first ROM file; the first one free unless told |
| `--name` | The name of the ROM, that of its file unless told |
| `--label` | The label of the group |
| `--mask` | The mask of the addresses read in the group: a memory of 32 KB seen everywhere is `&7FFF` |
| `--machines` | The machines the group is meant for, separated by commas |
| `--lz4` | Compress the file |

## set

```bash
crocli set set.cro --group 1 --number 2 --label "With Utopia" --machines 6128,6128+
```

Changes the number, the label, the mask or the machines of a group.

## remove

```bash
crocli remove set.cro --group 1
crocli remove set.cro --group 0 --page 2,3
```

Removes a group, or some of its ROMs.

## extract

```bash
crocli extract set.cro folder
crocli extract games.cro second.cpr --group 1
```

Writes each ROM in a file of a folder (`G00P02_AMSDOS.rom`: group, page, name), or one group as a `.cpr` or a `.cro` file.

## pack, unpack

```bash
crocli pack set.cro
crocli unpack set.cro plain.cro
```

Compresses or uncompresses a CRO, in place or in another file. Every command takes both; a file that is compressed stays so when it is changed.
