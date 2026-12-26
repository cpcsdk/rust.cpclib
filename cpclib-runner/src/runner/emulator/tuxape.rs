//! TuxAPE, by Thomas Bressel: <https://tuxape.amstariga.fr> (sources:
//! <https://github.com/thomas-bressel/tux-ape>).
//!
//! A C++20 / Qt 6 re-implementation of WinAPE 2.0 Beta 2 (same functions, same file formats, same
//! interface layout), for Linux on a 64-bit PC. Its command line is `tuxape [--sym <file>]...
//! [--tape <file>] [--insert <drive>:<file>]... [<disc>]`: the optional positional argument is the
//! disc put in drive A:, `--insert B:file` the one for drive B:. There is no option to load a
//! snapshot, to run a program or to type keys: those are menu entries of the window.
//!
//! The author publishes the builds on his site, not as GitHub releases:
//! `telechargements/tuxape-<version>-linux-x86_64.tar.gz` (about 40 MB) and a `.deb` package. The
//! archive unpacks to a `tuxape-<version>-linux-x86_64` folder holding the program (executable), Qt,
//! the ROMs (`roms/`), the profiles and the folders it works in; it keeps everything there, so it is
//! run in its own folder. Its `LICENCE.txt` allows to use, copy and give it away whole and free of
//! charge.
//!
//! The site keeps the current version only: an older one disappears. Hence no version here: the
//! current one is asked to the file the site's own pages take it from, and the archive's folder loses
//! its version once unpacked.

use std::io::Read;

use cpclib_common::camino::{Utf8Path, Utf8PathBuf};
use cpclib_common::network;

use crate::delegated::{
    ArchiveFormat, DelegateApplicationDescription, DownloadableInformation, DynamicUrlInformation,
    ExecutableInformation, InternetDynamicCompiledApplication, MutiplatformUrls
};
use crate::event::EventObserver;
use crate::runner::exec::RunInDir;

pub const TUXAPE_CMD: &str = "tuxape";

const TUXAPE_SITE: &str = "https://tuxape.amstariga.fr";

/// The folder of the program in the install folder
const TUXAPE_FOLDER: &str = "tuxape";

#[derive(Default, Clone, Debug, PartialEq, Eq, Hash)]
pub enum TuxApeVersion {
    /// The one of the site: it keeps no other
    #[default]
    Current
}

impl TuxApeVersion {
    pub fn get_command(&self) -> &str {
        TUXAPE_CMD
    }

    /// Where the ROMs of the emulator are (it ships all of Amstrad's)
    pub fn roms_folder(&self) -> Utf8PathBuf {
        self.configuration::<()>()
            .cache_folder()
            .join(TUXAPE_FOLDER)
            .join("roms")
    }

    pub fn configuration<E: EventObserver>(&self) -> DelegateApplicationDescription<E> {
        InternetDynamicCompiledApplication::configuration(self)
    }
}

/// The address of the current build, from the description of the site (`{"version": "1.2.0", ...}`).
fn archive_url(site: &str) -> Result<String, String> {
    let site: serde_json::Value = serde_json::from_str(site).map_err(|e| e.to_string())?;
    let version = site["version"]
        .as_str()
        .filter(|version| {
            !version.is_empty() && version.chars().all(|c| c.is_ascii_alphanumeric() || c == '.')
        })
        .ok_or("the site of TuxAPE does not give its version")?;
    Ok(format!(
        "{TUXAPE_SITE}/telechargements/tuxape-{version}-linux-x86_64.tar.gz"
    ))
}

impl DynamicUrlInformation for TuxApeVersion {
    // Linux only: no other build is published.
    fn dynamic_download_urls(&self) -> Result<MutiplatformUrls, String> {
        let mut site = String::new();
        network::download(&format!("{TUXAPE_SITE}/assets/data/site.json"))?
            .read_to_string(&mut site)
            .map_err(|e| e.to_string())?;
        Ok(MutiplatformUrls::builder()
            .linux(archive_url(&site)?)
            .build())
    }
}

impl ExecutableInformation for TuxApeVersion {
    fn target_os_folder(&self) -> &'static str {
        "TuxAPE"
    }

    fn target_os_exec_fname(&self) -> &'static str {
        "tuxape/tuxape"
    }

    // It finds roms/, profile/, plugins/... beside the executable (and its Qt in qt/).
    fn target_os_run_in_dir(&self) -> RunInDir {
        RunInDir::AppDir
    }
}

/// `tuxape-<version>-linux-x86_64`, the only folder of the archive, becomes `tuxape`.
fn rename_versioned_folder(install: &Utf8Path) -> Result<(), String> {
    let folder = fs_err::read_dir(install)
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .find(|entry| entry.file_name().to_string_lossy().starts_with("tuxape-"))
        .ok_or_else(|| format!("no tuxape-<version> folder in {install}"))?;
    fs_err::rename(folder.path(), install.join(TUXAPE_FOLDER)).map_err(|e| e.to_string())
}

impl DownloadableInformation for TuxApeVersion {
    fn target_os_archive_format(&self) -> ArchiveFormat {
        ArchiveFormat::TarGz
    }

    // An archive does not always keep the executable bit.
    fn target_os_postinstall<E: EventObserver>(&self) -> Option<crate::delegated::PostInstall<E>> {
        let post_install: Box<crate::delegated::PostInstallFn<E>> = Box::new(|d, _o| {
            rename_versioned_folder(&d.cache_folder())?;

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;

                let fname = d.exec_fname();
                let mut perms = fs_err::metadata(&fname)
                    .map_err(|e| format!("Failed to inspect {fname}: {e}"))?
                    .permissions();
                perms.set_mode(perms.mode() | 0o111);
                fs_err::set_permissions(&fname, perms)
                    .map_err(|e| format!("Failed to make {fname} executable: {e}"))?;
            }
            Ok(())
        });
        Some(post_install.into())
    }
}

impl InternetDynamicCompiledApplication for TuxApeVersion {}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn the_current_version_is_the_one_the_site_gives() {
        assert_eq!(
            archive_url(r#"{"version": "1.2.0", "year": "2026", "pages": []}"#).as_deref(),
            Ok("https://tuxape.amstariga.fr/telechargements/tuxape-1.2.0-linux-x86_64.tar.gz")
        );
        for wrong in ["<html>", "{}", r#"{"version": ""}"#, r#"{"version": "../x"}"#] {
            assert!(archive_url(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn it_is_run_in_a_folder_without_its_version() {
        let version = TuxApeVersion::default();
        let conf = version.configuration::<()>();
        assert!(conf.custom_install.is_none());
        assert!(conf.exec_fname().ends_with("TuxAPE/tuxape/tuxape"));
        assert!(version.roms_folder().ends_with("TuxAPE/tuxape/roms"));

        let install = std::env::temp_dir().join(format!("cpclib-tuxape-{}", std::process::id()));
        let install = Utf8Path::from_path(&install).unwrap();
        assert!(rename_versioned_folder(install).is_err());
        fs_err::create_dir_all(install.join("tuxape-1.2.0-linux-x86_64/roms")).unwrap();
        rename_versioned_folder(install).unwrap();
        let renamed = install.join("tuxape/roms").exists();
        fs_err::remove_dir_all(install).unwrap();
        assert!(renamed);
    }
}
