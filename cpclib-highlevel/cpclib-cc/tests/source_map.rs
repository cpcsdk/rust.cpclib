//! The lines of C are known in the snapshots and by the debugger

mod common;
use camino_tempfile::tempdir;
use common::with_stack;
use cpclib_asm::assembler::listing_output::SourceMapFile;
use cpclib_cc::{Options, build};

const MAIN: &str = "#include \"tool.h\"
volatile unsigned char v;
#include_asm \"hand.asm\"
extern void hand(void);

void main(void)
{
    v = 1;
    while (v < 9) {
        add(v);
    }
    __asm
        ld a,(v)
        xor 7
    __endasm;
    hand();
}
";
const TOOL: &str = "extern volatile unsigned char v;
static void add(unsigned char n) {
    v = n * 2 + 1;
}
";
const HAND: &str = "hand:\n    halt\n    ret\n";

#[test]
fn the_lines_of_c_are_known() {
    let dir = tempdir().unwrap();
    for (name, text) in [("main.c", MAIN), ("tool.h", TOOL), ("hand.asm", HAND)] {
        fs_err::write(dir.path().join(name), text).unwrap();
    }
    for optimise in [false, true] {
        let (sna, map) = (dir.path().join("out.sna"), dir.path().join("out.map"));
        let options = Options {
            inputs: vec![dir.path().join("main.c")],
            source_map: Some(map.clone()),
            optimise,
            evaluate: optimise,
            ..Default::default()
        };
        let output = sna.clone();
        with_stack(move || build(&options, &output).unwrap_or_else(|e| panic!("{e}")));
        // the ROMs are not connected, as the program may be under 0x4000
        assert_eq!(fs_err::read(&sna).unwrap()[0x40], 0x8D);
        let file = SourceMapFile::from_json(&fs_err::read_to_string(&map).unwrap()).unwrap();
        let image = file.image_bytes();
        let code = |name: &str, line: u32| -> Vec<u8> {
            file.map
                .rows
                .iter()
                .filter(|row| {
                    row.line == line
                        && file.map.files[row.file as usize].ends_with(&format!("/{name}"))
                })
                .flat_map(|row| {
                    let start = row.physical as usize;
                    image[start..start + row.len as usize].to_vec()
                })
                .collect()
        };
        let text = |name: &str, line| format!("{name}:{line} optimised: {optimise}");
        // v = 1
        let store = code("main.c", 8);
        assert!(
            store.starts_with(&[0x3E, 1]) || store.starts_with(&[0x21, 1, 0]),
            "{}: {store:x?}",
            text("main.c", 8)
        );
        assert!(!code("main.c", 9).is_empty(), "{}", text("main.c", 9));
        assert!(!code("tool.h", 3).is_empty(), "{}", text("tool.h", 3));
        // assembly in C
        assert_eq!(code("main.c", 13)[0], 0x3A);
        assert_eq!(code("main.c", 14), [0xEE, 7]);
        // and in its own file
        assert_eq!(code("hand.asm", 2), [0x76]);
        // our routines remain in the assembly source
        assert!(
            file.map.rows.iter().any(|row| {
                row.len > 0 && file.map.files[row.file as usize].ends_with("/out.asm")
            })
        );

        let snapshot = cpclib_sna::Snapshot::load(&sna).unwrap();
        let lines: Vec<_> = snapshot
            .chunks()
            .iter()
            .filter(|chunk| chunk.code().as_str() == "SRCL")
            .collect();
        assert_eq!(lines.len(), 1);
        let packed = String::from_utf8_lossy(lines[0].data()).into_owned();
        assert!(
            packed.contains("main.c") && packed.contains("tool.h"),
            "{packed}"
        );
    }
}
