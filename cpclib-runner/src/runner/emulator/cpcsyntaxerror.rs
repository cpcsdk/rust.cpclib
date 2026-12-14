use std::fmt::Display;

use crate::delegated::{
    ArchiveFormat, DownloadableInformation, ExecutableInformation, GithubCompiledApplication,
    GithubInformation
};
#[cfg(unix)]
use crate::event::EventObserver;
use crate::runner::exec::RunInDir;

/// CPCSyntaxError, by WacKEDmaN: https://github.com/WacKEDmaN/CPCSyntaxError
///
/// The window build takes its media with `--load <file>` (a `.dsk`, `.sna`,
/// `.cpr` or a tape, as the Media menu loads them) and types `--command
/// <text>` afterwards (`\n` is Enter). `--csl <script>` is a separate,
/// windowless CSL player, so it is not used to launch it.
pub const CPCSYNTAXERROR_CMD: &str = "cpcse";

#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub enum CpcSyntaxErrorVersion {
    V0_6_2,
    V0_14_2,
    // 0.14.2's release is no longer on GitHub (checked 2026-12-14)
    #[default]
    V0_23_0
}

impl Display for CpcSyntaxErrorVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CPCSyntaxError {}", self.version_name())
    }
}

impl GithubCompiledApplication for CpcSyntaxErrorVersion {}

impl ExecutableInformation for CpcSyntaxErrorVersion {
    fn target_os_folder(&self) -> &'static str {
        match self {
            Self::V0_6_2 => "CPCSyntaxError_0.6.2",
            Self::V0_14_2 => "CPCSyntaxError_0.14.2",
            Self::V0_23_0 => "CPCSyntaxError_0.23.0"
        }
    }

    // The zips are unpacked without their top folder; the tar.gz keeps it.
    fn target_os_exec_fname(&self) -> &'static str {
        match self {
            Self::V0_6_2 => {
                #[cfg(target_os = "windows")]
                return "cpcse.exe";
                #[cfg(target_os = "macos")]
                return "CPCSyntaxError.app/Contents/MacOS/cpcse";
                #[cfg(not(any(target_os = "windows", target_os = "macos")))]
                return "CPCSyntaxError-linux-x86_64-v0.6.2/cpcse";
            },
            Self::V0_14_2 => {
                #[cfg(target_os = "windows")]
                return "cpcse.exe";
                #[cfg(target_os = "macos")]
                return "CPCSyntaxError.app/Contents/MacOS/cpcse";
                #[cfg(not(any(target_os = "windows", target_os = "macos")))]
                return "CPCSyntaxError-linux-x86_64-v0.14.2/cpcse";
            },
            Self::V0_23_0 => {
                #[cfg(target_os = "windows")]
                return "cpcse.exe";
                #[cfg(target_os = "macos")]
                return "CPCSyntaxError.app/Contents/MacOS/cpcse";
                #[cfg(not(any(target_os = "windows", target_os = "macos")))]
                return "CPCSyntaxError-linux-x86_64-v0.23.0/cpcse";
            }
        }
    }

    // It finds roms/ and sounds/ beside the executable.
    fn target_os_run_in_dir(&self) -> RunInDir {
        RunInDir::AppDir
    }
}

impl GithubInformation for CpcSyntaxErrorVersion {
    fn project(&self) -> &'static str {
        "CPCSyntaxError"
    }

    fn owner(&self) -> &'static str {
        "WacKEDmaN"
    }

    fn version_name(&self) -> &'static str {
        match self {
            Self::V0_6_2 => "v0.6.2",
            Self::V0_14_2 => "v0.14.2",
            Self::V0_23_0 => "v0.23.0"
        }
    }

    fn linux_key(&self) -> Option<&'static str> {
        match self {
            Self::V0_6_2 => Some("CPCSyntaxError-linux-x86_64-v0.6.2.tar.gz"),
            Self::V0_14_2 => Some("CPCSyntaxError-linux-x86_64-v0.14.2.tar.gz"),
            Self::V0_23_0 => Some("CPCSyntaxError-linux-x86_64-v0.23.0.tar.gz")
        }
    }

    fn windows_key(&self) -> Option<&'static str> {
        match self {
            Self::V0_6_2 => Some("CPCSyntaxError-win64-v0.6.2.zip"),
            Self::V0_14_2 => Some("CPCSyntaxError-win64-v0.14.2.zip"),
            Self::V0_23_0 => Some("CPCSyntaxError-win64-v0.23.0.zip")
        }
    }

    fn macos_key(&self) -> Option<&'static str> {
        match self {
            Self::V0_6_2 => Some("CPCSyntaxError-macos-universal-v0.6.2.zip"),
            Self::V0_14_2 => Some("CPCSyntaxError-macos-universal-v0.14.2.zip"),
            Self::V0_23_0 => Some("CPCSyntaxError-macos-universal-v0.23.0.zip")
        }
    }
}

impl DownloadableInformation for CpcSyntaxErrorVersion {
    fn target_os_archive_format(&self) -> ArchiveFormat {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        return ArchiveFormat::Zip;
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        return ArchiveFormat::TarGz;
    }

    // An archive does not always keep the executable bit.
    #[cfg(unix)]
    fn target_os_postinstall<E: EventObserver>(&self) -> Option<crate::delegated::PostInstall<E>> {
        let post_install: Box<crate::delegated::PostInstallFn<E>> = Box::new(|d, _o| {
            use std::os::unix::fs::PermissionsExt;

            let fname = d.exec_fname();
            let mut perms = fs_err::metadata(&fname)
                .map_err(|e| format!("Failed to inspect {fname}: {e}"))?
                .permissions();
            perms.set_mode(perms.mode() | 0o111);
            fs_err::set_permissions(&fname, perms)
                .map_err(|e| format!("Failed to make {fname} executable: {e}"))
        });
        Some(post_install.into())
    }
}
