//! The C programs built by `cpcc`: their errors and warnings.
//!
//! Only the files that a build file gives to `cpcc` are checked, with the options written
//! there. Any other C file is none of our business, and the language server of another tool may
//! take care of it.

use std::path::{Path, PathBuf};

use camino::{Utf8Path, Utf8PathBuf};
use cpclib_cc::cli::Args;
use cpclib_cc::{Found, Options, check};
use cpclib_common::clap::Parser;
use tower_lsp::lsp_types::*;

use crate::common::document::{Document, byte_offset_to_position};

/// The commands of a build file, whatever the key they are in
fn commands(value: &serde_yaml::Value, all: &mut Vec<String>) {
    match value {
        serde_yaml::Value::String(text) => all.push(text.clone()),
        serde_yaml::Value::Sequence(values) => values.iter().for_each(|v| commands(v, all)),
        serde_yaml::Value::Mapping(map) => map.values().for_each(|v| commands(v, all)),
        _ => {}
    }
}

/// The options of a `cpcc` command, whose paths are in `dir`
fn options_of(command: &str, dir: &Utf8Path) -> Option<Options> {
    let words = shlex::split(command)?;
    if words.first()?.trim_start_matches('-') != "cpcc" {
        return None;
    }
    let mut options = Args::try_parse_from(words).ok()?.options(false);
    for path in options.inputs.iter_mut().chain(&mut options.include_dirs) {
        *path = dir.join(&*path);
    }
    Some(options)
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs_err::canonicalize(a), fs_err::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b
    }
}

/// How the nearest build file that has `file` compiles it
fn options_for(file: &Path) -> Option<Options> {
    cpclib_project::build_defs::candidate_build_files(file)
        .into_iter()
        .find_map(|build_file| {
            let text = fs_err::read_to_string(&build_file).ok()?;
            let text = cpclib_project::jinja::expand(&text, build_file.parent()).ok()?;
            let dir = Utf8Path::from_path(build_file.parent()?)?;
            let mut all = Vec::new();
            commands(&serde_yaml::from_str(&text).ok()?, &mut all);
            all.iter()
                // several commands, one on each line
                .flat_map(|text| std::iter::once(text.as_str()).chain(text.lines()))
                .filter_map(|command| options_of(command, dir))
                .find(|options| {
                    options
                        .inputs
                        .iter()
                        .any(|input| same_file(input.as_std_path(), file))
                })
        })
}

fn diagnostic(found: &Found, file: &Path, text: &str) -> Diagnostic {
    let here = same_file(Path::new(&found.file), file);
    let (range, message) = if here {
        let position = |offset| byte_offset_to_position(text, offset);
        (
            Range::new(position(found.range.start), position(found.range.end)),
            found.message.clone()
        )
    }
    else {
        // a header, another file, or the program as a whole
        let name = Utf8Path::new(&found.file).file_name();
        (
            Range::default(),
            match name {
                Some(name) if !name.starts_with('<') => format!("{name}: {}", found.message),
                _ => found.message.clone()
            }
        )
    };
    Diagnostic {
        range,
        severity: Some(if found.is_error {
            DiagnosticSeverity::ERROR
        }
        else {
            DiagnosticSeverity::WARNING
        }),
        source: Some("cpcc".into()),
        message,
        ..Default::default()
    }
}

/// The errors and the warnings of the program this file is in
pub fn analyze(document: &Document) -> Vec<Diagnostic> {
    let path: Option<PathBuf> = document.uri.to_file_path().ok();
    let Some(path) = path
    else {
        return Vec::new();
    };
    let Some(mut options) = options_for(&path)
    else {
        return Vec::new();
    };
    let text = document.text();
    options.unsaved = Utf8PathBuf::from_path_buf(path.clone())
        .ok()
        .map(|path| (path, text.clone()));
    check(&options)
        .iter()
        .map(|found| diagnostic(found, &path, &text))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_text(dir: &Path, name: &str, text: &str) -> Vec<Diagnostic> {
        analyze(&Document::new_with_language(
            Url::from_file_path(dir.join(name)).unwrap(),
            text.to_string(),
            1,
            Some("c")
        ))
    }

    #[test]
    fn errors_of_the_text_being_written() {
        let dir = std::env::temp_dir().join(format!("cpclib-lsp-c-{}", std::process::id()));
        fs_err::create_dir_all(dir.join("inc")).unwrap();
        fs_err::write(
            dir.join("bndbuild.yml"),
            "- tgt: demo.sna\n  dep: main.c\n  cmd:\n    - cpcc main.c other.c -I inc -D SPEED=3 -o demo.sna\n"
        )
        .unwrap();
        fs_err::write(dir.join("inc/tool.h"), "extern unsigned char v;\n").unwrap();
        fs_err::write(dir.join("other.c"), "unsigned char v;\n").unwrap();
        let good = "#include <tool.h>\nvoid main(void) {\n    v = SPEED;\n}\n";
        fs_err::write(dir.join("main.c"), good).unwrap();

        assert_eq!(check_text(&dir, "main.c", good), []);
        // the file on the disc still is the good one
        let found = check_text(&dir, "main.c", &good.replace("v =", "/* é */ w ="));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(found[0].range.start, Position::new(2, 12));
        assert_eq!(found[0].range.end, Position::new(2, 13));
        // somewhere else
        let found = check_text(&dir, "other.c", "unsigned char v\n");
        assert!(!found.is_empty());
        // not for us
        assert_eq!(check_text(&dir, "unknown.c", "class X {};"), []);
        fs_err::remove_dir_all(&dir).unwrap();
    }
}
