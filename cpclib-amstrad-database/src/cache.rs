//! What was downloaded stays on disk, so that the same job is not done twice: the files of the
//! productions, the screenshots, the lists and sheets that cost many requests.
//!
//! The folder is `cache` next to the secrets' (`$BEMU_CONFIG_DIR/cache`, else the platform's
//! configuration folder of bemu). A key (an address, a name) gives a file named by its hash, and a
//! small `.meta` file with what the bytes are (the name of a download, its type, when it was saved).
//! The folder is kept under a size: the oldest entries go first.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The most the folder holds, in bytes.
const MAX_BYTES: u64 = 512 << 20;

/// What a key holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cached {
    /// The name the bytes had when they were fetched (a download's file name).
    pub name: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

/// The folder of the cache: `None` without a place to put it (no home folder).
pub fn directory() -> Option<PathBuf> {
    crate::secrets::directory()?.parent().map(|dir| dir.join("cache"))
}

/// A stable hash of `key` (the same on every run and platform), as hex.
fn hash(key: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.bytes() {
        h ^= u64::from(byte);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The bytes kept for `key`, if they are there and younger than `ttl` (`None`: for ever).
pub fn get(key: &str, ttl: Option<Duration>) -> Option<Cached> {
    get_in(&directory()?, key, ttl)
}

/// Keep `bytes` for `key`.
pub fn put(key: &str, name: &str, content_type: &str, bytes: &[u8]) {
    if let Some(dir) = directory() {
        put_in(&dir, key, name, content_type, bytes);
    }
}

/// Keep `bytes` in the cache folder under `name`, for the user to look at (a page a site answered
/// that nothing could read): the path, if it could be written.
pub fn save_note(name: &str, bytes: &[u8]) -> Option<PathBuf> {
    let dir = directory()?;
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(crate::net::safe_file_name(name));
    std::fs::write(&path, bytes).ok()?;
    Some(path)
}

/// A picture: from the cache, else fetched (and kept).
pub fn image(client: &crate::net::Client, url: &str) -> Result<Vec<u8>, String> {
    let key = format!("image:{url}");
    if let Some(hit) = get(&key, None) {
        return Ok(hit.bytes);
    }
    let response = client.get(url)?;
    // a page (an error page) is not a picture
    if response.is_web_page() {
        return Err(format!("{url}: not a picture"));
    }
    put(&key, "", &response.content_type, &response.body);
    Ok(response.body)
}

/// Where the bytes of `key` would be (for a file the user is told about).
pub fn path_of(key: &str) -> Option<PathBuf> {
    Some(directory()?.join(format!("{}.bin", hash(key))))
}

/// Forget `key`.
pub fn remove(key: &str) {
    if let Some(dir) = directory() {
        let h = hash(key);
        let _ = std::fs::remove_file(dir.join(format!("{h}.bin")));
        let _ = std::fs::remove_file(dir.join(format!("{h}.meta")));
    }
}

fn get_in(dir: &std::path::Path, key: &str, ttl: Option<Duration>) -> Option<Cached> {
    let h = hash(key);
    let meta = std::fs::read_to_string(dir.join(format!("{h}.meta"))).ok()?;
    let meta: serde_json::Value = serde_json::from_str(&meta).ok()?;
    // the key itself is kept: a hash that meets another key's is not taken for it
    if meta["key"].as_str()? != key {
        return None;
    }
    if let Some(ttl) = ttl {
        if now().saturating_sub(meta["saved"].as_u64()?) > ttl.as_secs() {
            return None;
        }
    }
    let bytes = std::fs::read(dir.join(format!("{h}.bin"))).ok()?;
    if meta["size"].as_u64() != Some(bytes.len() as u64) {
        return None;
    }
    Some(Cached {
        name: meta["name"].as_str().unwrap_or_default().to_owned(),
        content_type: meta["content_type"].as_str().unwrap_or_default().to_owned(),
        bytes,
    })
}

fn put_in(dir: &std::path::Path, key: &str, name: &str, content_type: &str, bytes: &[u8]) {
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let h = hash(key);
    // the bytes first: a meta file without its bytes is not a hit (the size is checked)
    let bin = dir.join(format!("{h}.bin"));
    let meta = serde_json::json!({
        "key": key, "name": name, "content_type": content_type, "saved": now(), "size": bytes.len(),
    });
    if std::fs::write(&bin, bytes).is_ok() {
        let _ = std::fs::write(dir.join(format!("{h}.meta")), meta.to_string());
        trim_in(dir, MAX_BYTES);
    }
}

/// Remove the oldest entries until the folder holds at most `max` bytes.
fn trim_in(dir: &std::path::Path, max: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "bin"))
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            Some((meta.modified().ok()?, meta.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort();
    for (_, size, path) in files {
        if total <= max {
            break;
        }
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("meta"));
        total -= size;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bemu-cache-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn what_is_put_is_got_with_its_name() {
        let dir = folder("roundtrip");
        assert!(get_in(&dir, "https://e.org/a.zip", None).is_none());
        put_in(&dir, "https://e.org/a.zip", "game.zip", "application/zip", b"PK..");
        let hit = get_in(&dir, "https://e.org/a.zip", None).unwrap();
        assert_eq!((hit.name.as_str(), hit.content_type.as_str(), hit.bytes.as_slice()), ("game.zip", "application/zip", &b"PK.."[..]));
        assert!(get_in(&dir, "https://e.org/other.zip", None).is_none());
        // young enough, then (by the clock of the meta file) too old
        assert!(get_in(&dir, "https://e.org/a.zip", Some(Duration::from_secs(60))).is_some());
        let meta = dir.join(format!("{}.meta", hash("https://e.org/a.zip")));
        let old = std::fs::read_to_string(&meta).unwrap().replace(&format!("\"saved\":{}", now()), "\"saved\":1000");
        std::fs::write(&meta, old).unwrap();
        assert!(get_in(&dir, "https://e.org/a.zip", Some(Duration::from_secs(60))).is_none());
        assert!(get_in(&dir, "https://e.org/a.zip", None).is_some(), "no limit: still there");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cut_file_is_not_a_hit() {
        let dir = folder("cut");
        put_in(&dir, "k", "n", "t", b"abcdef");
        std::fs::write(dir.join(format!("{}.bin", hash("k"))), b"abc").unwrap();
        assert!(get_in(&dir, "k", None).is_none(), "the size is checked");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_oldest_go_first_when_the_folder_is_full() {
        let dir = folder("trim");
        put_in(&dir, "old", "o", "t", &[1; 100]);
        std::thread::sleep(Duration::from_millis(30));
        put_in(&dir, "new", "n", "t", &[2; 100]);
        trim_in(&dir, 150);
        assert!(get_in(&dir, "old", None).is_none());
        assert!(get_in(&dir, "new", None).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_hash_is_stable() {
        assert_eq!(hash("abc"), "e71fa2190541574b");
    }
}
