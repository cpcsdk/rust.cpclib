pub mod ace;
#[cfg(feature = "screenshot")]
pub mod ace_api;
pub mod amspirit;
pub mod amspiritlite;
pub mod amspiritlite_api;
pub mod bemu;
pub mod cadence;
pub mod caprice_forever;
pub mod cpcec;
pub mod cpcemu;
pub mod cpcemupower;
pub mod cpcsyntaxerror;
pub mod drawncpc;
pub mod emulator1984;
#[cfg(feature = "screenshot")]
pub mod js1984_robot_api;
pub mod koncepcja;
#[cfg(all(feature = "screenshot", unix))]
pub mod native1984_monitor;
pub mod retrovm;
pub mod sugarbox;
#[cfg(feature = "screenshot")]
pub mod sugarbox_api;
pub mod tuxape;
pub mod winape;

use std::path::absolute;

pub use ace::*;
pub use amspirit::*;
pub use amspiritlite::*;
use bemu::{BEMU_CMD, BemuVersion};
use cadence::{CADENCE_CMD, CadenceVersion};
use caprice_forever::{CAPRICEFOREVER_CMD, CapriceForeverVersion};
pub use cpcec::*;
use cpcemu::{CPCEMU_CMD, CpcEmuVersion};
use cpcemupower::{CPCEMUPOWER_CMD, CpcEmuPowerVersion};
use cpclib_common::camino::{Utf8Path, Utf8PathBuf};
use cpclib_common::event::EventObserver;
use cpcsyntaxerror::{CPCSYNTAXERROR_CMD, CpcSyntaxErrorVersion};
use drawncpc::{DRAWNCPC_CMD, DrawnCpcVersion};
use emulator1984::{EMULATOR_1984_CMD, Emulator1984Version};
use koncepcja::{KONCEPCJA_CMD, KoncepcjaVersion};
use retrovm::{RETROVM_CMD, RetroVmVersion};
pub use sugarbox::*;
use tuxape::{TUXAPE_CMD, TuxApeVersion};
pub use winape::*;

use crate::delegated::{
    DelegateApplicationDescription, GithubCompiledApplication, InternetDynamicCompiledApplication,
    InternetStaticCompiledApplication
};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Emulator {
    Ace(AceVersion),
    Amspirit(AmspiritVersion),
    AmspiritLite(AmspiritLiteVersion),
    Bemu(BemuVersion),
    Cadence(CadenceVersion),
    CapriceForever(CapriceForeverVersion),
    CpcEmu(CpcEmuVersion),
    Cpcec(CpcecVersion),
    CpcEmuPower(CpcEmuPowerVersion),
    CpcSyntaxError(CpcSyntaxErrorVersion),
    Emulator1984(Emulator1984Version),
    Koncepcja(KoncepcjaVersion),
    DrawnCpc(DrawnCpcVersion),
    RetroVm(RetroVmVersion),
    TuxApe(TuxApeVersion),
    Winape(WinapeVersion),
    SugarBoxV2(SugarBoxV2Version)
}

impl Default for Emulator {
    fn default() -> Self {
        Emulator::Ace(AceVersion::default())
    }
}

impl Emulator {
    pub fn ace_version(&self) -> Option<&AceVersion> {
        match self {
            Emulator::Ace(v) => Some(v),
            _ => None
        }
    }

    pub fn is_ace(&self) -> bool {
        matches!(self, Emulator::Ace(_))
    }

    pub fn is_amspirit(&self) -> bool {
        matches!(self, Emulator::Amspirit(_))
    }

    pub fn is_cpcec(&self) -> bool {
        matches!(self, Emulator::Cpcec(_))
    }

    pub fn is_winape(&self) -> bool {
        matches!(self, Emulator::Winape(_))
    }

    pub fn is_caprice_forever(&self) -> bool {
        matches!(self, Emulator::CapriceForever(_))
    }

    pub fn is_cpcemupower_forever(&self) -> bool {
        matches!(self, Emulator::CpcEmuPower(_))
    }

    pub fn get_command(&self) -> &str {
        match self {
            Emulator::Ace(_) => ACE_CMD,
            Emulator::Amspirit(_) => AMSPIRIT_CMD,
            Emulator::AmspiritLite(_) => AMSPIRIT_LITE_CMD,
            Emulator::Bemu(_) => BEMU_CMD,
            Emulator::Cadence(_) => CADENCE_CMD,
            Emulator::CapriceForever(_) => CAPRICEFOREVER_CMD,
            Emulator::CpcEmu(_) => CPCEMU_CMD,
            Emulator::Cpcec(_) => CPCEC_CMD,
            Emulator::Winape(_) => WINAPE_CMD,
            Emulator::SugarBoxV2(_) => SUGARBOX_V2_CMD,
            Emulator::CpcEmuPower(_cpc_emu_power_version) => CPCEMUPOWER_CMD,
            Emulator::CpcSyntaxError(_) => CPCSYNTAXERROR_CMD,
            Emulator::Emulator1984(_) => EMULATOR_1984_CMD,
            Emulator::Koncepcja(_) => KONCEPCJA_CMD,
            Emulator::DrawnCpc(_) => DRAWNCPC_CMD,
            Emulator::RetroVm(_) => RETROVM_CMD,
            Emulator::TuxApe(_) => TUXAPE_CMD
        }
    }

    pub fn window_name_corresponds(&self, window_name: &str) -> bool {
        let window_name = window_name.trim();
        match self {
            Emulator::Ace(_) => window_name.starts_with("ACE-DL -"),
            Emulator::CpcEmu(_) => window_name.contains("CPCemu"),
            Emulator::Cpcec(_) => window_name.starts_with("CPCEC "),
            Emulator::Winape(_) => window_name.starts_with("Windows Amstrad Plus"),
            Emulator::Amspirit(_) => window_name.starts_with("AMSpiriT"),
            // "AMSpiriT Lite 1.14.3 (SDL2)" and the Qt builds both lead with
            // the product name, so the full one distinguishes it from its
            // bigger sibling above.
            Emulator::AmspiritLite(_) => window_name.starts_with("AMSpiriT Lite"),
            // minifb's window carries the name of the program
            Emulator::Bemu(_) => window_name.to_lowercase().contains("bemu"),
            Emulator::Cadence(_) => window_name.starts_with("Cadence"),
            Emulator::SugarBoxV2(_) => window_name.to_lowercase().starts_with("sugarbox"),
            Emulator::CpcEmuPower(_) => window_name.starts_with("CPCEPower"),
            Emulator::CapriceForever(_caprice_forever_version) => {
                window_name.starts_with("CaPriCe Forever")
            },
            Emulator::CpcSyntaxError(_) => window_name.starts_with("CPCSyntaxError"),
            // on macOS its title is the machine and its keys: "CPC 6128  |  F4 = screenshot ..."
            Emulator::Emulator1984(_) => {
                window_name.starts_with("1984") || window_name.contains("F4 = screenshot")
            },
            // "konCePCja 6.4.2"
            Emulator::Koncepcja(_) => window_name.starts_with("konCePCja"),
            Emulator::DrawnCpc(_) => window_name.starts_with("DrawnCPC"),
            Emulator::RetroVm(_) => {
                // 2.0 beta1 (macOS): its window is "RVM Emu Window"
                window_name.starts_with("Retro Virtual Machine") || window_name == "RVM Emu Window"
            },
            Emulator::TuxApe(_) => window_name.starts_with("TuxAPE")
        }
    }

    pub fn screenshots_folder(&self) -> Utf8PathBuf {
        match self {
            Emulator::Ace(v) => v.screenshots_folder(),
            _ => unimplemented!()
        }
    }

    pub fn roms_folder(&self) -> Utf8PathBuf {
        match self {
            Emulator::Ace(v) => v.roms_folder(),
            Emulator::Cpcec(v) => v.roms_folder(),
            Emulator::Winape(v) => v.roms_folder(),
            Emulator::Emulator1984(v) => v.roms_folder(),
            Emulator::Bemu(v) => v.roms_folder(),
            Emulator::TuxApe(v) => v.roms_folder(),
            _ => unimplemented!()
        }
    }

    pub fn albireo_folder(&self) -> Utf8PathBuf {
        match self {
            Emulator::Ace(v) => v.albireo_folder(),
            _ => unimplemented!()
        }
    }

    /// Handle filename to make them work properly using wine
    pub fn wine_compatible_fname(&self, p: &Utf8Path) -> Result<Utf8PathBuf, String> {
        let abspath = absolute(p).map_err(|e| e.to_string())?;
        let abspath = Utf8PathBuf::from_path_buf(abspath).map_err(|_e| "File error".to_owned())?;
        if cfg!(target_os = "windows") {
            Ok(abspath)
        }
        else {
            Ok(("Z:".to_owned() + abspath.as_str()).into())
        }
    }

    /// A file name to give on the command line of an emulator that runs in
    /// its own folder (`RunInDir::AppDir`): absolute, and seen through wine
    /// when its Windows build is the one that runs.
    pub fn launch_fname(&self, p: &Utf8Path) -> Result<Utf8PathBuf, String> {
        let exec_fname = self.configuration::<()>().exec_fname;
        if cfg!(target_os = "linux") && exec_fname.to_lowercase().ends_with(".exe") {
            self.wine_compatible_fname(p)
        }
        else {
            let abspath = absolute(p).map_err(|e| e.to_string())?;
            Utf8PathBuf::from_path_buf(abspath).map_err(|_e| "File error".to_owned())
        }
    }

    pub fn accept_hfe(&self) -> bool {
        matches!(
            self,
            Emulator::Ace(_)
                | Emulator::SugarBoxV2(_)
                | Emulator::Amspirit(_)
                | Emulator::CpcSyntaxError(_)
        )
    }

    /// Whether this emulator accepts a CSL (CPC Script Language) file
    /// directly as a launch argument - AMSpiriT (`--csl=<path>`) and
    /// SugarboxV2 (`-s`/`--csl <path>`, "Run a CSL script on start",
    /// confirmed against Tom1975/SugarboxV2's own documented CLI flags).
    /// Everyone else needs its instructions translated/replayed instead
    /// (see `EmulatorConf::args_for_emu`'s non-native branch, and
    /// `cpclib_runner::csl_interpreter` for `.csl` files supplied
    /// directly rather than synthesized from an `EmulatorConf`).
    pub fn accept_csl(&self) -> bool {
        matches!(self, Emulator::Amspirit(_) | Emulator::SugarBoxV2(_))
    }
}

impl Emulator {
    pub fn configuration<E: EventObserver>(&self) -> DelegateApplicationDescription<E> {
        match self {
            Emulator::Ace(v) => v.configuration(),
            Emulator::CpcEmu(v) => v.configuration(),
            Emulator::Cpcec(v) => v.configuration(),
            Emulator::Winape(v) => v.configuration(),
            Emulator::Amspirit(v) => v.configuration(),
            Emulator::AmspiritLite(v) => v.configuration(),
            Emulator::Bemu(v) => v.configuration(),
            Emulator::Cadence(v) => v.configuration(),
            Emulator::Emulator1984(v) => v.configuration(),
            Emulator::CpcSyntaxError(v) => v.configuration(),
            Emulator::Koncepcja(v) => v.configuration(),
            Emulator::DrawnCpc(v) => v.configuration(),
            Emulator::SugarBoxV2(v) => v.configuration(),
            Emulator::CpcEmuPower(v) => v.configuration(),
            Emulator::CapriceForever(v) => v.configuration(),
            Emulator::RetroVm(v) => v.configuration(),
            Emulator::TuxApe(v) => v.configuration()
        }
    }
}

#[cfg(test)]
mod test {
    use cpclib_common::network;

    use super::{CpcEmuVersion, RetroVmVersion, SugarBoxV2Version, WinapeVersion};
    use crate::delegated::{DynamicUrlInformation, GithubInformation, StaticInformation};
    use crate::runner::emulator::{AceVersion, AmspiritVersion};

    #[test]
    fn test_download_ace() {
        let urls = AceVersion::default().dynamic_download_urls().unwrap();
        assert!(network::download(dbg!(urls.linux.as_ref().unwrap())).is_ok());
        assert!(network::download(dbg!(urls.windows.as_ref().unwrap())).is_ok());
    }

    #[test]
    fn test_download_sugarbox() {
        let urls = SugarBoxV2Version::default().github_download_urls().unwrap();
        assert!(network::download(dbg!(urls.linux.as_ref().unwrap())).is_ok());
        assert!(network::download(dbg!(urls.windows.as_ref().unwrap())).is_ok());
    }

    #[test]
    fn test_download_winape() {
        let urls = WinapeVersion::default().static_download_urls();
        assert!(network::download(dbg!(urls.linux.as_ref().unwrap())).is_ok());
        assert!(network::download(dbg!(urls.windows.as_ref().unwrap())).is_ok());
    }

    #[test]
    fn test_download_amspirit() {
        let urls = AmspiritVersion::default().static_download_urls();
        assert!(network::download(dbg!(urls.linux.as_ref().unwrap())).is_ok());
        assert!(network::download(dbg!(urls.windows.as_ref().unwrap())).is_ok());
    }

    #[test]
    fn only_amspirit_and_sugarbox_accept_csl_natively() {
        use super::*;

        // Confirmed against each emulator's own documented CLI flags:
        // AMSpiriT's `--csl=<path>` and SugarboxV2's `-s, --csl <script>`
        // ("Run a CSL script on start", Tom1975/SugarboxV2's own docs).
        assert!(Emulator::Amspirit(AmspiritVersion::default()).accept_csl());
        assert!(Emulator::SugarBoxV2(SugarBoxV2Version::default()).accept_csl());

        // Every other variant - including AmspiritLite, which is a
        // different binary with its own HTTP API rather than a `--csl`
        // flag - must not claim native support.
        assert!(!Emulator::Ace(AceVersion::default()).accept_csl());
        assert!(
            !Emulator::AmspiritLite(crate::runner::emulator::AmspiritLiteVersion::default())
                .accept_csl()
        );
        assert!(
            !Emulator::Cadence(crate::runner::emulator::CadenceVersion::default()).accept_csl()
        );
        assert!(
            !Emulator::CapriceForever(crate::runner::emulator::CapriceForeverVersion::default())
                .accept_csl()
        );
        assert!(!Emulator::CpcEmu(CpcEmuVersion::default()).accept_csl());
        assert!(!Emulator::Cpcec(crate::runner::emulator::CpcecVersion::default()).accept_csl());
        assert!(
            !Emulator::CpcEmuPower(crate::runner::emulator::CpcEmuPowerVersion::default())
                .accept_csl()
        );
        assert!(
            !Emulator::Emulator1984(crate::runner::emulator::Emulator1984Version::default())
                .accept_csl()
        );
        assert!(!Emulator::RetroVm(RetroVmVersion::default()).accept_csl());
        // CPCSyntaxError's `--csl` is a windowless player, not a launch option
        assert!(!Emulator::CpcSyntaxError(super::CpcSyntaxErrorVersion::default()).accept_csl());
        assert!(!Emulator::Koncepcja(super::KoncepcjaVersion::default()).accept_csl());
        assert!(!Emulator::Winape(WinapeVersion::default()).accept_csl());
    }

    #[test]
    fn test_download_retrovm() {
        let urls = RetroVmVersion::default().static_download_urls();
        assert!(network::download(dbg!(urls.linux.as_ref().unwrap())).is_ok());
        assert!(network::download(dbg!(urls.windows.as_ref().unwrap())).is_ok());
        assert!(network::download(dbg!(urls.macos.as_ref().unwrap())).is_ok());
    }

    #[test]
    fn test_download_cpcsyntaxerror() {
        let urls = super::CpcSyntaxErrorVersion::default()
            .github_download_urls()
            .unwrap();
        assert!(network::download(dbg!(urls.linux.as_ref().unwrap())).is_ok());
        assert!(network::download(dbg!(urls.windows.as_ref().unwrap())).is_ok());
        assert!(network::download(dbg!(urls.macos.as_ref().unwrap())).is_ok());
    }

    #[test]
    fn test_download_koncepcja() {
        let urls = super::KoncepcjaVersion::default()
            .github_download_urls()
            .unwrap();
        assert!(network::download(dbg!(urls.windows.as_ref().unwrap())).is_ok());
        assert!(network::download(dbg!(urls.macos.as_ref().unwrap())).is_ok());
    }

    #[test]
    fn test_download_cpcemu() {
        let urls = CpcEmuVersion::default().static_download_urls();
        assert!(network::download(dbg!(urls.windows.as_ref().unwrap())).is_ok());
        assert!(network::download(dbg!(urls.macos.as_ref().unwrap())).is_ok());
    }
}
