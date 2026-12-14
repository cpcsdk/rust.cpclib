use std::fmt::Display;

use crate::delegated::{
    ArchiveFormat, DelegateApplicationDescription, DownloadableInformation, GithubInformation
};
use crate::event::EventObserver;
use crate::runner::exec::RunInDir;

/// DrawnCPC, by taublast: https://github.com/taublast/DrawnCPC
///
/// An Amstrad CPC 6128 (no Plus). `DrawnCPC [file]`: its only argument is a
/// disc (`.dsk`) or a tape (`.cdt`, `.tzx`) put in the drive or the deck; it
/// loads no snapshot. Its window is named "DrawnCPC".
pub const DRAWNCPC_CMD: &str = "drawncpc";

#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub enum DrawnCpcVersion {
    #[default]
    V1_0_18
}

impl Display for DrawnCpcVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DrawnCPC {}", self.version_name())
    }
}

impl GithubInformation for DrawnCpcVersion {
    fn project(&self) -> &'static str {
        "DrawnCPC"
    }

    fn owner(&self) -> &'static str {
        "taublast"
    }

    fn version_name(&self) -> &'static str {
        match self {
            Self::V1_0_18 => "v1.0.18"
        }
    }

    // There is no Linux build in the releases, so Linux runs the Windows one through wine.
    fn linux_key(&self) -> Option<&'static str> {
        self.windows_key()
    }

    // a single executable, no archive
    fn windows_key(&self) -> Option<&'static str> {
        match self {
            Self::V1_0_18 => Some("DrawnCPC-1018-win64.exe")
        }
    }

    // the app bundle, for Apple silicon and Intel
    fn macos_key(&self) -> Option<&'static str> {
        match self {
            Self::V1_0_18 => Some("DrawnCPC-1018-mac.zip")
        }
    }
}

impl DownloadableInformation for DrawnCpcVersion {
    fn target_os_archive_format(&self) -> ArchiveFormat {
        #[cfg(target_os = "macos")]
        return ArchiveFormat::Zip;
        #[cfg(not(target_os = "macos"))]
        return ArchiveFormat::Raw;
    }
}

impl DrawnCpcVersion {
    fn target_folder(&self) -> &'static str {
        match self {
            Self::V1_0_18 => "DrawnCPC_1.0.18"
        }
    }

    fn target_exec_fname(&self) -> &'static str {
        // the zip's top folder (DrawnCPC.app) is not kept when it is unpacked
        #[cfg(target_os = "macos")]
        return "Contents/MacOS/DrawnCPC";
        #[cfg(not(target_os = "macos"))]
        return "DrawnCPC.exe";
    }

    pub fn configuration<E: EventObserver>(&self) -> DelegateApplicationDescription<E> {
        let builder = DelegateApplicationDescription::builder()
            .download_fn_url(self)
            .folder(self.target_folder())
            .archive_format(self.target_os_archive_format())
            .exec_fname(self.target_exec_fname())
            .in_dir(RunInDir::AppDir);

        // the executable is downloaded as it is: saved under the name it is run by
        #[cfg(not(target_os = "macos"))]
        let builder = builder.download_fname(self.target_exec_fname());

        builder.build()
    }
}
