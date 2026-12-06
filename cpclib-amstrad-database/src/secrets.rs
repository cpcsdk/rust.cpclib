//! The secrets of the user (an API key): never in the repository, never in a log or an URL.
//!
//! A secret comes from the environment (`DEMOZOO_API_KEY` for `demozoo`: what tests and CI use),
//! else from a file of the user's configuration folder (`<config>/bemu/secrets/<name>`, readable
//! by the user only), where the window's form saves it.

use std::path::PathBuf;

/// A secret value: it never shows in `Debug` or `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into().trim().to_owned())
    }

    /// The value, to put in a header: nowhere else.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl std::fmt::Display for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("***")
    }
}

/// The environment variable of the secret `name` (`demozoo` -> `DEMOZOO_API_KEY`).
fn variable(name: &str) -> String {
    format!("{}_API_KEY", name.to_ascii_uppercase().replace('-', "_"))
}

/// The folder of the secrets: `$BEMU_CONFIG_DIR/secrets`, else the platform's configuration
/// folder of bemu.
///
/// `None` without a place to put them (no home folder): a secret is then never written to a folder
/// relative to wherever the program runs (it could be a work tree).
pub fn directory() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("BEMU_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir).join("secrets"));
    }
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let dir = if cfg!(target_os = "windows") {
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("bemu"))
    } else if cfg!(target_os = "macos") {
        home().map(|h| h.join("Library/Application Support/bemu"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| home().map(|h| h.join(".config")))
            .map(|d| d.join("bemu"))
    };
    dir.map(|d| d.join("secrets"))
}

/// The secret `name`, if the environment or the user's folder has it.
pub fn get(name: &str) -> Option<Secret> {
    if let Ok(value) = std::env::var(variable(name)) {
        if !value.trim().is_empty() {
            return Some(Secret::new(value));
        }
    }
    let value = std::fs::read_to_string(directory()?.join(name)).ok()?;
    (!value.trim().is_empty()).then(|| Secret::new(value))
}

/// Keep the secret `name` for the next runs: a file of the user's folder, for the user only.
pub fn set(name: &str, value: &Secret) -> Result<(), String> {
    let dir = directory().ok_or("no folder of the user to keep a secret in")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(name);
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        // a file that was there keeps its mode otherwise
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        file.write_all(value.expose().as_bytes())
            .map_err(|e| format!("{}: {e}", path.display()))
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&path, value.expose()).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// Forget the secret `name` (its file; the environment is not ours).
pub fn forget(name: &str) {
    if let Some(dir) = directory() {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_never_shows() {
        let secret = Secret::new("  abc.def \n");
        assert_eq!(format!("{secret:?} {secret}"), "Secret(***) ***");
        assert_eq!(secret.expose(), "abc.def");
        assert_eq!(variable("demozoo"), "DEMOZOO_API_KEY");
        assert_eq!(variable("cpc-power"), "CPC_POWER_API_KEY");
    }
}
