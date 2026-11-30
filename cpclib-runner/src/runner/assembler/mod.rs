pub mod fantams;
pub mod rasm;
pub mod sjasmplus;
pub mod uz80;
#[cfg(feature = "vasm")]
pub mod vasm;

use cpclib_common::event::EventObserver;
pub use fantams::{FANTAMS_CMD, FantamsVersion};
pub use rasm::{RASM_CMD, RasmVersion};
pub use sjasmplus::{SJASMPLUS_CMD, SjasmplusVersion};
use uz80::{UZ80_CMD, Uz80Version};
#[cfg(feature = "vasm")]
pub use vasm::{VASM_CMD, VasmVersion};

use crate::delegated::{
    DelegateApplicationDescription, GithubCompilableApplication, InternetStaticCompiledApplication
};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ExternAssembler {
    Fantams(FantamsVersion),
    Rasm(RasmVersion),
    Sjasmplus(SjasmplusVersion),
    Uz80(Uz80Version),
    #[cfg(feature = "vasm")]
    Vasm(VasmVersion)
}

impl ExternAssembler {
    pub fn get_command(&self) -> &str {
        match self {
            ExternAssembler::Fantams(_) => FANTAMS_CMD,
            ExternAssembler::Rasm(_) => RASM_CMD,
            #[cfg(feature = "vasm")]
            ExternAssembler::Vasm(_) => VASM_CMD,
            ExternAssembler::Uz80(_) => UZ80_CMD,
            ExternAssembler::Sjasmplus(_) => SJASMPLUS_CMD
        }
    }

    pub fn configuration<E: EventObserver>(&self) -> DelegateApplicationDescription<E> {
        match self {
            ExternAssembler::Fantams(f) => f.configuration(),
            ExternAssembler::Rasm(r) => r.configuration(),
            ExternAssembler::Sjasmplus(r) => r.configuration(),
            ExternAssembler::Uz80(u) => u.configuration(),
            #[cfg(feature = "vasm")]
            ExternAssembler::Vasm(r) => r.configuration()
        }
    }

    /// Returns all ExternAssembler variants for testing
    pub fn all() -> impl Iterator<Item = Self> {
        #[allow(unused_mut)]
        let mut all = vec![
            Self::Fantams(Default::default()),
            Self::Rasm(Default::default()),
            Self::Sjasmplus(Default::default()),
            Self::Uz80(Default::default()),
        ];
        #[cfg(feature = "vasm")]
        all.push(Self::Vasm(Default::default()));
        all.into_iter()
    }
}
#[cfg(test)]
mod test {
    use cpclib_common::network;

    use super::RasmVersion;
    use crate::delegated::GithubInformation;
    #[cfg(feature = "vasm")]
    use crate::delegated::StaticInformation;
    use crate::runner::assembler::SjasmplusVersion;
    #[cfg(feature = "vasm")]
    use crate::runner::assembler::VasmVersion;

    #[test]
    fn test_download_rasm() {
        let urls = RasmVersion::default().github_download_urls().unwrap();
        assert!(network::download(dbg!(&urls.linux.unwrap())).is_ok());
        assert!(network::download(dbg!(&urls.windows.unwrap())).is_ok());
    }

    #[test]
    fn test_download_sjasmplus() {
        let urls = SjasmplusVersion::default().github_download_urls().unwrap();
        assert!(network::download(dbg!(&urls.linux.unwrap())).is_ok());
        assert!(network::download(dbg!(&urls.windows.unwrap())).is_ok());
    }

    #[test]
    #[cfg(feature = "vasm")]
    fn test_download_vasm() {
        let urls = VasmVersion::default().static_download_urls();
        assert!(network::download(dbg!(urls.linux.as_ref().unwrap())).is_ok());
        assert!(network::download(dbg!(urls.windows.as_ref().unwrap())).is_ok());
    }
}
