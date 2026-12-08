use std::sync::OnceLock;

use cpclib_common::event::EventObserver;

use crate::delegated::{
    ArchiveFormat, DelegateApplicationDescription, DownloadableInformation, ExecutableInformation,
    InternetStaticCompiledApplication, MutiplatformUrls, PostInstallFn, StaticInformation
};
use crate::runner::exec::RunInDir;

pub const AMSPIRIT_CMD: &str = "amspirit";

#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub enum AmspiritVersion {
    #[default]
    V2_04b,
    V2_03b,
    V2RC2,
    V2RC1,
    Rc1_01
}

impl InternetStaticCompiledApplication for AmspiritVersion {}

impl ExecutableInformation for AmspiritVersion {
    fn target_os_folder(&self) -> &'static str {
        match self {
            Self::V2RC2 => "CPC_AMSpiriT_v2.01b_Win_x64",
            Self::V2RC1 => "CPC_AMSpiriT_v2.00b_Win_x64",
            Self::Rc1_01 => "CPC_AMSpiriT_RC_v1.01_Win_x64",
            Self::V2_03b => "CPC_AMSpiriT_v2.03b_Win_x64",
            Self::V2_04b => "CPC_AMSpiriT_v2.04b_Win_x64"
        }
    }

    fn target_os_exec_fname(&self) -> &'static str {
        match self {
            Self::V2RC2 => "CPC_AMSpiriT_v2.01b_Win_x64\\Amspirit v2.01b_x64.exe",
            Self::V2RC1 => "CPC_AMSpiriT_v2.00b_Win_x64\\Amspirit v2.00b_x64.exe",
            Self::Rc1_01 => "CPC_AMSpiriT_RC_v1.01_Win_x64\\Amspirit_v1.01_RC_x64.exe",
            Self::V2_03b => "CPC_AMSpiriT_v2.03b_Win_x64\\Amspirit v2.03b_x64.exe",
            // a zip, whose single root folder is unwrapped on extraction (the
            // 7z archives of the other versions keep theirs)
            Self::V2_04b => "Amspirit v2.04b_x64.exe"
        }
    }

    fn target_os_run_in_dir(&self) -> RunInDir {
        RunInDir::AppDir
    }
}

impl StaticInformation for AmspiritVersion {
    fn static_download_urls(&self) -> &'static MutiplatformUrls {
        match self {
            Self::V2RC2 => {
                static URLS: OnceLock<MutiplatformUrls> = OnceLock::new();
                URLS.get_or_init(|| {
                    MutiplatformUrls::builder()
                        .linux("https://www.amspirit.fr/content/files/2025/08/CPC_AMSpiriT_v2.01b_Win_x64.7z")
                        .windows("https://www.amspirit.fr/content/files/2025/08/CPC_AMSpiriT_v2.01b_Win_x64.7z")
                        .haiku("https://www.amspirit.fr/content/files/2025/08/CPC_AMSpiriT_v2.01b_Win_x64.7z")
                        .build()
                })
            },
            Self::V2RC1 => {
                static URLS1: OnceLock<MutiplatformUrls> = OnceLock::new();
                URLS1.get_or_init(|| {
                    MutiplatformUrls::builder()
                        .linux("https://www.amspirit.fr/content/files/2025/07/CPC_AMSpiriT_v2_RC1_Win_x64.7z")
                        .windows("https://www.amspirit.fr/content/files/2025/07/CPC_AMSpiriT_v2_RC1_Win_x64.7z")
                        .haiku("https://www.amspirit.fr/content/files/2025/07/CPC_AMSpiriT_v2_RC1_Win_x64.7z")
                        .build()
                })
            },
            Self::Rc1_01 => {
                static URLS2: OnceLock<MutiplatformUrls> = OnceLock::new();
                URLS2.get_or_init(|| {
                    MutiplatformUrls::builder()
                        .linux("https://www.amspirit.fr/content/files/2024/04/CPC_AMSpiriT_RC_v1.01_Win_x64.7z")
                        .windows("https://www.amspirit.fr/content/files/2024/04/CPC_AMSpiriT_RC_v1.01_Win_x64.7z")
                        .haiku("https://www.amspirit.fr/content/files/2024/04/CPC_AMSpiriT_RC_v1.01_Win_x64.7z")
                        .build()
                })
            },
            Self::V2_03b => {
                static URLS3: OnceLock<MutiplatformUrls> = OnceLock::new();
                URLS3.get_or_init(|| {
                    MutiplatformUrls::builder()
                        .linux("https://www.amspirit.fr/content/files/2025/10/CPC_AMSpiriT_v2.03b_Win_x64.7z")
                        .windows("https://www.amspirit.fr/content/files/2025/10/CPC_AMSpiriT_v2.03b_Win_x64.7z")
                        .haiku("https://www.amspirit.fr/content/files/2025/10/CPC_AMSpiriT_v2.03b_Win_x64.7z")
                        .build()
                })
            },
            Self::V2_04b => {
                static URLS4: OnceLock<MutiplatformUrls> = OnceLock::new();
                URLS4.get_or_init(|| {
                    MutiplatformUrls::builder()
                        .linux("https://amspirit.fr/content/files/2026/09/CPC_AMSpiriT_v2.04b_Win_x64.zip")
                        .windows("https://amspirit.fr/content/files/2026/09/CPC_AMSpiriT_v2.04b_Win_x64.zip")
                        .haiku("https://amspirit.fr/content/files/2026/09/CPC_AMSpiriT_v2.04b_Win_x64.zip")
                        .build()
                })
            }
        }
    }
}

impl DownloadableInformation for AmspiritVersion {
    #[cfg(feature = "archive-7z")]
    fn target_os_archive_format(&self) -> ArchiveFormat {
        match self {
            // republished by its author as a zip
            Self::V2_04b => ArchiveFormat::Zip,
            _ => ArchiveFormat::SevenZ
        }
    }

    #[cfg(not(feature = "archive-7z"))]
    fn target_os_archive_format(&self) -> ArchiveFormat {
        ArchiveFormat::Zip
    }

    fn target_os_postinstall<E: EventObserver>(&self) -> Option<crate::delegated::PostInstall<E>> {
        let owned_original = match self {
            Self::Rc1_01 => "CPC_AMSpiriT_RC_v1.01_Win_x64/Amspirit v1.01_RC_x64.exe".to_owned(),
            _ => {
                return None;
            }
        };
        let owned_result = self.target_os_exec_fname().to_owned();

        let post_install: Box<PostInstallFn<E>> =
            Box::new(move |d: &DelegateApplicationDescription<E>, _o: &E| {
                fs_err::rename(
                    d.cache_folder().join(&owned_original),
                    d.cache_folder().join(&owned_result)
                )
                .map_err(|e| e.to_string())
            });

        Some(post_install.into())
    }
}
