//! AMSpiriT Lite - a portable build of the AMSpiriT emulator.
//!
//! A separate emulator from [`super::amspirit`], not a variant of it: different
//! releases, different command line, and on Linux a different renderer
//! entirely. Upstream ships three unrelated packages per release - a Qt build
//! for Windows and macOS, and an SDL/ImGui AppImage for Linux - so the URL, the
//! archive format and the executable name all differ by platform rather than
//! only the URL.
//!
//! It also carries an embedded HTTP debug server, which is why it is worth
//! having: it can answer far more than the wasm emulator can.

use cpclib_common::camino::{Utf8Path, Utf8PathBuf};

use crate::delegated::{
    ArchiveFormat, DelegateApplicationDescription, PostInstallFn, UrlGenerator
};
use crate::event::EventObserver;

pub const AMSPIRIT_LITE_CMD: &str = "amspiritlite";

pub const DOWNLOAD_URL_V1_14_WINDOWS: &str = "https://github.com/AMSpiriT-Emulator/amspirit-releases/releases/download/Lite-1.14.3/Amspirit-lite-Qt-1.14.3-win64.zip";
pub const DOWNLOAD_URL_V1_14_MACOS: &str = "https://github.com/AMSpiriT-Emulator/amspirit-releases/releases/download/Lite-1.14.3/Amspirit-lite-Qt-1.14.3-mac-arm64.dmg";
/// SDL rather than Qt on Linux: the Qt build of this release does not work
/// there, which is why the three platforms do not share a package.
pub const DOWNLOAD_URL_V1_14_LINUX: &str = "https://github.com/AMSpiriT-Emulator/amspirit-releases/releases/download/Lite-1.14.3/Amspirit-Lite-SDL-ImGui-1.14.3-x86_64.AppImage";

/// 1.14.3's releases are gone from GitHub: 1.16.0 is published by the author
/// on amspirit.fr, as zips - the Qt build on Windows and macOS, and a zip
/// containing the Qt AppImage on Linux.
pub const DOWNLOAD_URL_V1_16_WINDOWS: &str =
    "https://amspirit.fr/content/files/2026/09/Amspirit-Lite-Qt-1.16.0-win64.zip";
pub const DOWNLOAD_URL_V1_16_MACOS: &str =
    "https://amspirit.fr/content/files/2026/09/Amspirit-Lite-Qt-1.16.0-mac-arm64.zip";
pub const DOWNLOAD_URL_V1_16_LINUX: &str =
    "https://amspirit.fr/content/files/2026/09/Amspirit-Lite-Qt-1.16.0-x86_64-appimage.zip";

pub const DOWNLOAD_URL_V1_18_WINDOWS: &str =
    "https://github.com/AMSpiriT-Emulator/amspirit-releases/releases/download/Lite-1.18.3/Amspirit-Lite-Qt-1.18.3-win64.zip";
pub const DOWNLOAD_URL_V1_18_MACOS: &str =
    "https://github.com/AMSpiriT-Emulator/amspirit-releases/releases/download/Lite-1.18.3/Amspirit-Lite-Qt-1.18.3-mac-arm64.dmg";
pub const DOWNLOAD_URL_V1_18_LINUX: &str =
    "https://github.com/AMSpiriT-Emulator/amspirit-releases/releases/download/Lite-1.18.3/Amspirit-Lite-Qt-1.18.3-x86_64.AppImage";

#[derive(Default, Clone, Debug, PartialEq, Eq, Hash)]
pub enum AmspiritLiteVersion {
    V1_16_0,
    #[default]
    V1_18_3,
    V1_14_3
}

impl AmspiritLiteVersion {
    pub fn get_command(&self) -> &str {
        AMSPIRIT_LITE_CMD
    }

    fn target_folder(&self) -> &'static str {
        match self {
            Self::V1_14_3 => "amspirit_lite_1.14.3",
            Self::V1_16_0 => "amspirit_lite_1.16.0",
            Self::V1_18_3 => "amspirit_lite_1.18.3"
        }
    }

    #[cfg(target_os = "windows")]
    fn target_url_generator(&self) -> UrlGenerator {
        match self {
            Self::V1_14_3 => DOWNLOAD_URL_V1_14_WINDOWS,
            Self::V1_16_0 => DOWNLOAD_URL_V1_16_WINDOWS,
            Self::V1_18_3 => DOWNLOAD_URL_V1_18_WINDOWS
        }
        .into()
    }

    #[cfg(target_os = "linux")]
    fn target_url_generator(&self) -> UrlGenerator {
        match self {
            Self::V1_14_3 => DOWNLOAD_URL_V1_14_LINUX,
            Self::V1_16_0 => DOWNLOAD_URL_V1_16_LINUX,
            Self::V1_18_3 => DOWNLOAD_URL_V1_18_LINUX
        }
        .into()
    }

    #[cfg(target_os = "macos")]
    fn target_url_generator(&self) -> UrlGenerator {
        match self {
            Self::V1_14_3 => DOWNLOAD_URL_V1_14_MACOS,
            Self::V1_16_0 => DOWNLOAD_URL_V1_16_MACOS,
            Self::V1_18_3 => DOWNLOAD_URL_V1_18_MACOS
        }
        .into()
    }

    fn target_exec_fname(&self) -> &'static str {
        #[cfg(target_os = "windows")]
        {
            return match self {
                Self::V1_14_3 => "Amspirit-Lite-Qt.exe",
                Self::V1_16_0 => "Amspirit-Lite-Qt.exe",
                Self::V1_18_3 => "amspirit-lite-qt.exe"
            };
        }

        #[cfg(target_os = "linux")]
        {
            match self {
                Self::V1_14_3 => "Amspirit-Lite-SDL-ImGui-1.14.3-x86_64.AppImage",
                Self::V1_16_0 => "Amspirit-Lite-Qt-1.16.0-x86_64.AppImage",
                Self::V1_18_3 => "Amspirit-Lite-Qt-1.18.3-x86_64.AppImage"
            }
        }

        #[cfg(target_os = "macos")]
        {
            return match self {
                Self::V1_14_3 => "Amspirit-Lite.app/Contents/MacOS/Amspirit-Lite",
                Self::V1_16_0 => "amspirit-lite-qt.app/Contents/MacOS/amspirit-lite-qt",
                Self::V1_18_3 => "amspirit-lite-qt.app/Contents/MacOS/amspirit-lite-qt"
            };
        }
    }

    fn target_archive_format(&self) -> ArchiveFormat {
        #[cfg(target_os = "windows")]
        {
            return ArchiveFormat::Zip;
        }

        // An AppImage is the executable; there is nothing to unpack - unless it
        // comes in a zip, as it does since 1.16.0.
        #[cfg(target_os = "linux")]
        {
            match self {
                Self::V1_14_3 => ArchiveFormat::Raw,
                Self::V1_16_0 => ArchiveFormat::Zip,
                Self::V1_18_3 => ArchiveFormat::Raw
            }
        }

        // A `.dmg` is mounted rather than extracted, which the post-install
        // step below does (1.14.3), or unzipped there (1.16.0), then unpacked.
        #[cfg(target_os = "macos")]
        {
            return match self {
                Self::V1_14_3 => ArchiveFormat::Raw,
                Self::V1_16_0 => ArchiveFormat::Zip,
                Self::V1_18_3 => ArchiveFormat::Raw
            };
        }
    }

    pub fn configuration<E: EventObserver>(&self) -> DelegateApplicationDescription<E> {
        let builder = DelegateApplicationDescription::builder()
            .download_fn_url(self.target_url_generator())
            .folder(self.target_folder())
            .archive_format(self.target_archive_format())
            .exec_fname(self.target_exec_fname());

        // A downloaded AppImage arrives without its executable bit.
        #[cfg(target_os = "linux")]
        let builder = {
            let post_install: Box<PostInstallFn<E>> = Box::new(
                |desc: &DelegateApplicationDescription<E>, _o: &E| -> Result<(), String> {
                    ensure_executable(&desc.exec_fname())
                }
            );
            builder.post_install(post_install)
        };

        // The dmg/disk image is mounted rather than extracted, which the post-install
        // step below does. The download_fname ensures the DMG is saved with a proper
        // filename in the cache folder (rather than trying to save inside the not-yet-
        // existing app bundle via exec_fname). Only used on Raw-format (DMG) builds;
        // Zip-format builds ignore it.
        #[cfg(target_os = "macos")]
        let builder = {
            let post_install: Box<PostInstallFn<E>> = Box::new(
                |desc: &DelegateApplicationDescription<E>, _o: &E| -> Result<(), String> {
                    install_dmg(desc)
                }
            );
            match self {
                Self::V1_14_3 => builder.download_fname("Amspirit-Lite-1.14.3-mac-arm64.dmg").post_install(post_install),
                Self::V1_16_0 => builder.download_fname("Amspirit-Lite-Qt-1.16.0-mac-arm64.zip").post_install(post_install),
                Self::V1_18_3 => builder.download_fname("Amspirit-Lite-Qt-1.18.3-mac-arm64.dmg").post_install(post_install),
            }
        };

        builder.build()
    }
}

/// Unpack the dmg left in the cache folder into the app bundle `exec_fname`
/// lives in, then drop the dmg. Returns `Ok(())` when no dmg is present
/// (e.g. the 1.16.0 macOS release ships as a zip that extracts directly).
#[cfg(target_os = "macos")]
fn install_dmg<E: EventObserver>(desc: &DelegateApplicationDescription<E>) -> Result<(), String> {
    let cache_folder = desc.cache_folder();

    let dmg = match fs_err::read_dir(&cache_folder)
        .map_err(|e| format!("Unable to list {cache_folder}: {e}"))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "dmg"))
        .and_then(|path| Utf8PathBuf::from_path_buf(path).ok())
    {
        Some(dmg) => dmg,
        None => return Ok(()),
    };

    let bundle = desc.exec_fname.split('/').next().unwrap_or_default();

    super::cadence::install_macos_dmg_release(&cache_folder, &dmg, bundle, None)?;
    fs_err::remove_file(&dmg).map_err(|e| format!("Unable to remove {dmg}: {e}"))
}

#[cfg(target_os = "linux")]
fn ensure_executable(path: &Utf8Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;

    let mut permissions = fs_err::metadata(path)
        .map_err(|e| format!("Unable to inspect {path}: {e}"))?
        .permissions();
    permissions.set_mode(permissions.mode() | 0o111);
    fs_err::set_permissions(path, permissions)
        .map_err(|e| format!("Unable to make {path} executable: {e}"))
}

#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
fn ensure_executable(_path: &Utf8Path) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1.16.0: one package per platform, on the author's own site - a Qt
    /// build on Windows, macOS, and Linux (zip containing AppImage).
    #[test]
    fn the_current_release_is_a_zip_per_platform() {
        assert!(DOWNLOAD_URL_V1_16_WINDOWS.starts_with("https://amspirit.fr/content/files/"));
        assert!(DOWNLOAD_URL_V1_16_WINDOWS.ends_with(".zip"));
        assert!(DOWNLOAD_URL_V1_16_MACOS.starts_with("https://amspirit.fr/content/files/"));
        assert!(DOWNLOAD_URL_V1_16_MACOS.ends_with(".zip"));
        assert!(DOWNLOAD_URL_V1_16_LINUX.starts_with("https://amspirit.fr/content/files/"));
        assert!(DOWNLOAD_URL_V1_16_LINUX.ends_with(".zip"));
        assert_ne!(DOWNLOAD_URL_V1_16_WINDOWS, DOWNLOAD_URL_V1_16_LINUX);
        assert_ne!(DOWNLOAD_URL_V1_16_MACOS, DOWNLOAD_URL_V1_16_LINUX);
    }

    /// 1.18.3: Qt builds from GitHub releases - Windows zip, macOS dmg,
    /// Linux AppImage.
    #[test]
    fn the_current_release_is_a_qt_package_per_platform() {
        assert!(DOWNLOAD_URL_V1_18_WINDOWS.starts_with("https://github.com/AMSpiriT-Emulator/amspirit-releases/releases/download/Lite-1.18.3/"));
        assert!(DOWNLOAD_URL_V1_18_WINDOWS.ends_with(".zip"));
        assert!(DOWNLOAD_URL_V1_18_MACOS.starts_with("https://github.com/AMSpiriT-Emulator/amspirit-releases/releases/download/Lite-1.18.3/"));
        assert!(DOWNLOAD_URL_V1_18_MACOS.ends_with(".dmg"));
        assert!(DOWNLOAD_URL_V1_18_LINUX.starts_with("https://github.com/AMSpiriT-Emulator/amspirit-releases/releases/download/Lite-1.18.3/"));
        assert!(DOWNLOAD_URL_V1_18_LINUX.ends_with(".AppImage"));
        assert_ne!(DOWNLOAD_URL_V1_18_WINDOWS, DOWNLOAD_URL_V1_18_LINUX);
        assert_ne!(DOWNLOAD_URL_V1_18_MACOS, DOWNLOAD_URL_V1_18_LINUX);
    }

    /// Three platforms, three unrelated packages.
    ///
    /// Upstream shipped a Qt build for Windows and macOS and an SDL/ImGui
    /// AppImage for Linux, so unlike most emulators here the URL, the archive
    /// format *and* the executable name all differ per platform. (1.14.3: its
    /// GitHub releases are gone, the addresses are kept for the record.)
    #[test]
    fn every_platform_has_its_own_package() {
        for url in [
            DOWNLOAD_URL_V1_14_WINDOWS,
            DOWNLOAD_URL_V1_14_MACOS,
            DOWNLOAD_URL_V1_14_LINUX
        ] {
            assert!(
                url.starts_with("https://github.com/AMSpiriT-Emulator/"),
                "{url}"
            );
            assert!(url.contains("Lite-1.14"), "{url}");
        }
        assert!(DOWNLOAD_URL_V1_14_WINDOWS.ends_with(".zip"));
        assert!(DOWNLOAD_URL_V1_14_MACOS.ends_with(".dmg"));
        assert!(
            DOWNLOAD_URL_V1_14_LINUX.ends_with(".AppImage"),
            "the Qt build does not work on Linux for this release"
        );
        // Three different packages, not one URL reused.
        assert_ne!(DOWNLOAD_URL_V1_14_WINDOWS, DOWNLOAD_URL_V1_14_LINUX);
        assert_ne!(DOWNLOAD_URL_V1_14_MACOS, DOWNLOAD_URL_V1_14_LINUX);
    }

    /// The executable this platform will actually run matches the package it
    /// downloads - getting these out of step installs fine and launches
    /// nothing.
    #[test]
    fn the_executable_matches_the_package() {
        let version = AmspiritLiteVersion::default();
        let executable = version.target_exec_fname();

        #[cfg(target_os = "linux")]
        assert_eq!(executable, "Amspirit-Lite-Qt-1.18.3-x86_64.AppImage");
        #[cfg(target_os = "windows")]
        assert!(executable.ends_with(".exe"), "{executable}");
        #[cfg(target_os = "macos")]
        assert!(executable.contains("Contents/MacOS"), "{executable}");

        let v1_16 = AmspiritLiteVersion::V1_16_0.target_exec_fname();
        #[cfg(target_os = "linux")]
        assert_eq!(v1_16, "Amspirit-Lite-Qt-1.16.0-x86_64.AppImage");
        #[cfg(target_os = "windows")]
        assert!(v1_16.ends_with(".exe"), "{v1_16}");
        #[cfg(target_os = "macos")]
        assert!(v1_16.contains("Contents/MacOS"), "{v1_16}");
    }

    /// It is its own emulator, cached separately from AMSpiriT proper.
    #[test]
    fn it_does_not_share_a_cache_with_amspirit() {
        let folder = AmspiritLiteVersion::default().target_folder();
        assert!(folder.contains("lite"), "{folder}");
        assert!(
            folder.contains("1.18.3"),
            "and per release, so two versions never share one: {folder}"
        );
        assert_ne!(
            AmspiritLiteVersion::V1_14_3.target_folder(),
            AmspiritLiteVersion::V1_18_3.target_folder()
        );
        assert_ne!(
            AmspiritLiteVersion::V1_16_0.target_folder(),
            AmspiritLiteVersion::V1_18_3.target_folder()
        );
    }

    #[test]
    fn it_answers_to_its_own_command_name() {
        assert_eq!(AmspiritLiteVersion::default().get_command(), "amspiritlite");
    }
}
