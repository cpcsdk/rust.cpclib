//! The lines of C, for the debuggers and the emulators that show the source of what runs: BASM
//! knows the lines of the assembly we have written, and the comments there say where they come
//! from.

use camino::Utf8Path;
use cpclib_asm::assembler::listing_output::RawSourceMap;
use cpclib_c_preproc::Sources;

/// A file of [`Lines::files`], and a line from 1
type Place = (usize, u32);

/// Where the lines of our assembly source come from
#[derive(Clone, Debug, Default)]
pub(crate) struct Lines {
    /// The C files
    files: Vec<String>,
    /// For each line of the assembly source
    places: Vec<Option<Place>>
}

/// The place a comment like `main.c:12: a = b;` is about
fn place(line: &str, texts: &[(&str, Vec<&str>)]) -> Option<Place> {
    let note = line.strip_prefix("    ; ")?;
    texts.iter().enumerate().find_map(|(file, (name, lines))| {
        let rest = note.strip_prefix(name)?.strip_prefix(':')?;
        let (number, text) = rest.split_once(':')?;
        let number: usize = number.parse().ok()?;
        // two files may have the same name
        (lines.get(number.checked_sub(1)?)?.trim() == text.trim()).then_some((file, number as u32))
    })
}

impl Lines {
    pub(crate) fn new(assembly: &str, sources: &Sources) -> Self {
        let texts: Vec<(&str, Vec<&str>)> = sources
            .0
            .iter()
            .map(|source| {
                let name = source.name.rsplit(['/', '\\']).next().unwrap_or_default();
                (name, source.text.lines().collect())
            })
            .collect();
        let lines: Vec<&str> = assembly.lines().collect();
        let mut places = Vec::with_capacity(lines.len());
        let mut current: Option<Place> = None;
        let mut by_hand = false;
        for (i, line) in lines.iter().enumerate() {
            match line.trim() {
                "; noopt:begin" => by_hand = true,
                "; noopt:end" => by_hand = false,
                _ if by_hand => {
                    // the lines of a `__asm` block follow each other
                    if let Some((file, from)) = current
                        && !line.trim().is_empty()
                        && let Some(more) = texts[file]
                            .1
                            .iter()
                            .skip(from as usize)
                            .take(200)
                            .position(|text| text.trim() == line.trim())
                    {
                        current = Some((file, from + 1 + more as u32));
                    }
                },
                // the end of a function
                "" => current = None,
                // what comes before the first statement is for it
                label if label.ends_with(':') && label == *line => {
                    current = lines[i..]
                        .iter()
                        .take_while(|line| !line.is_empty())
                        .find_map(|line| place(line, &texts));
                },
                _ => current = place(line, &texts).or(current)
            }
            places.push(current);
        }
        Lines {
            files: sources.0.iter().map(|s| s.name.clone()).collect(),
            places
        }
    }

    /// Replace the lines of our assembly source, at `asm`, by those of C. Those that do not come
    /// from C, like the routines of the compiler, remain as they are.
    pub(crate) fn apply(&self, map: &mut RawSourceMap, asm: &Utf8Path) {
        let real = |name: &str| {
            fs_err::canonicalize(name)
                .ok()
                .and_then(|path| path.to_str().map(str::to_owned))
        };
        let Some(asm) = real(asm.as_str())
        else {
            return;
        };
        let ours: Vec<bool> = map
            .files
            .iter()
            .map(|name| real(name).as_ref() == Some(&asm))
            .collect();
        // the headers of the compiler are not on the disk
        let mut numbers: Vec<Option<u16>> = vec![None; self.files.len()];
        for (number, name) in numbers.iter_mut().zip(&self.files) {
            if let Some(name) = real(name) {
                let at = map.files.iter().position(|f| *f == name);
                *number = u16::try_from(at.unwrap_or(map.files.len())).ok();
                if at.is_none() {
                    map.files.push(name);
                }
            }
        }
        for row in map.rows.iter_mut() {
            if ours.get(row.file as usize) != Some(&true) {
                continue;
            }
            let place = (row.line as usize)
                .checked_sub(1)
                .and_then(|i| *self.places.get(i)?);
            if let Some((file, line)) = place
                && let Some(number) = numbers[file]
            {
                row.file = number;
                row.line = line;
                // the whole line
                row.column = 1;
                row.column_end = 1;
            }
        }
    }
}
