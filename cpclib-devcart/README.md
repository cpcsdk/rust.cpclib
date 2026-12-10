# cpclib-devcart

The DevCart is a development cartridge for the Amstrad CPC 6128 (design in progress). A PC sends it
a snapshot over the network; the card resets the CPC, takes the place of its lower ROM with a small
restore stub (`stub/restore.asm`), and the stub copies the snapshot's memory and hardware state from
the card before jumping to the snapshot's PC.

This crate holds what every incarnation of the card shares:

- `sna`: snapshots V1, V2 and V3 (with RLE-compressed `MEMx` chunks), parsed without `std`;
- `card`: the card's behaviour on the CPC's bus (the future CPLD's), the reference for the emulated
  card and the hardware;
- `protocol`: the frames between the PC and the card;
- `net` (feature `std`): the PC's TCP client, and a server for an emulated card;
- `cli` (feature `cli`): the `devcart` command, also a bndbuild task.

```sh
bemu --devcart                      # an emulated card on 127.0.0.1:6128
devcart sna demo.sna                # restore and run a snapshot
devcart --host 192.168.1.40 sna demo.sna
devcart rom 6 myrom.rom             # an upper ROM in slot 6
devcart console                     # what the CPC wrote on port &FBDF
```

In a `bndbuild.yml`:

```yaml
- tgt: cpc
  phony: true
  dep: demo.sna
  cmd: devcart sna demo.sna
```

## Card ports

| Port | Access | Meaning |
| --- | --- | --- |
| &FBD0 | write | page shown by the data window (&C000-&FFFF) |
| &FBD1 | write | bit 0: data window on |
| &FBD2 | read | `D` when a DevCart is present |
| &FBDF | write | a byte for the PC's console |

The stub is assembled with basm: after a change, run `basm restore.asm -o restore.bin` in `stub/`
(a test checks the binary matches the source).
