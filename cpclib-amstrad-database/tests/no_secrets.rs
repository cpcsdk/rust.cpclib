//! A key must never be committed: nothing of the crate (code, fixtures, tests) holds one.

use std::path::Path;

/// `Api-Key ` followed by what a key looks like (`xxxxxxxx.` and a long tail).
fn holds_a_key(text: &str) -> bool {
    text.match_indices("Api-Key ").any(|(at, _)| {
        let key: String = text[at + 8..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '.')
            .collect();
        key.len() >= 20 && key.contains('.')
    })
}

fn scan(dir: &Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "target") {
                scan(&path, found);
            }
        } else if let Ok(text) = std::fs::read_to_string(&path) {
            if holds_a_key(&text) {
                found.push(path.display().to_string());
            }
        }
    }
}

#[test]
fn no_api_key_is_in_the_crate() {
    let mut found = Vec::new();
    scan(Path::new(env!("CARGO_MANIFEST_DIR")), &mut found);
    assert!(found.is_empty(), "an API key is written in: {found:?}");
    // built here so that this file does not hold what it looks for
    let sample = format!("Authorization: Api-Key {}.{}", "AbCdEfGh", "0123456789abcdefghijklmnop");
    assert!(holds_a_key(&sample));
    assert!(!holds_a_key("format!(\"Api-Key {}\", key)"));
}
