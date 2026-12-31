# CROCLI - Containers of ROMs

CROCLI makes, shows, changes and takes apart CRO files, the containers of ROMs for every generation of Amstrad CPC.

## What are CRO Files?

The [CRO format](https://github.com/Logon-System/CRO-Format) groups ROMs in one file. Each **group** has a number, a label, an address mask and its ROMs; each **ROM** has a kind (`low`, `high`, `bankable` or `mf2`), a logical number (the one the CPC selects it by), a page and a name.

A group is what a machine uses at a time:

- bankable ROMs make a cartridge for the CPC Plus range (a CPR file holds one of them);
- low, high and Multiface II ROMs make the set of ROMs of a CPC.

CROCLI also reads and writes CRO files compressed as a whole in an LZ4 frame, the format of the `lz4` program: ROMs that look like each other are then stored once.

## Quick Start

```bash
# Show what a file holds, and what is wrong in it
crocli info set.cro

# Put cartridges in a CRO, a group each
crocli add games.cro first.cpr second.cpr

# Make a set of ROMs
crocli add set.cro os.rom --kind low --label "My 6128" --machines 6128
crocli add set.cro basic.rom --kind high --logical 0
crocli add set.cro amsdos.rom --kind high --logical 7

# Take a cartridge out of it
crocli extract games.cro second.cpr --group 1
```

## Integration with BndBuild

CROCLI can be used within [BndBuild](../bndbuild) build scripts using the `cro` command.

## See Also

- [Command Line Reference](cmdline.md) - Detailed documentation of all commands
- [CPRCLI](../cprcli/index.md) - The cartridges of the CPC Plus range
