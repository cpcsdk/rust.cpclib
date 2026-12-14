use crate::task::EMUCTRL_CMDS;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Emulator {
    /// The user directly access to the emulator and can only use the options as coded by the emulator author
    EmulatorProxy(cpclib_runner::runner::emulator::Emulator),
    /// The user use the cpclib abstraction over emulator and can automatize zome tasks or harmonize options
    EmulatorFacade
}

impl Emulator {
    pub fn get_command(&self) -> &str {
        match self {
            Emulator::EmulatorProxy(e) => e.get_command(),
            Emulator::EmulatorFacade => EMUCTRL_CMDS[0]
        }
    }

    pub fn new_cpcemupower_default() -> Self {
        Self::EmulatorProxy(cpclib_runner::runner::emulator::Emulator::CpcEmuPower(
            Default::default()
        ))
    }

    pub fn new_cpcemu_default() -> Self {
        Self::EmulatorProxy(cpclib_runner::runner::emulator::Emulator::CpcEmu(
            Default::default()
        ))
    }

    pub fn new_retrovm_default() -> Self {
        Self::EmulatorProxy(cpclib_runner::runner::emulator::Emulator::RetroVm(
            Default::default()
        ))
    }

    pub fn new_capriceforever_default() -> Self {
        Self::EmulatorProxy(cpclib_runner::runner::emulator::Emulator::CapriceForever(
            Default::default()
        ))
    }

    pub fn new_cadence_default() -> Self {
        Self::EmulatorProxy(cpclib_runner::runner::emulator::Emulator::Cadence(
            Default::default()
        ))
    }

    pub fn new_bemu_default() -> Self {
        Self::EmulatorProxy(cpclib_runner::runner::emulator::Emulator::Bemu(
            Default::default()
        ))
    }

    pub fn new_cpcsyntaxerror_default() -> Self {
        Self::EmulatorProxy(cpclib_runner::runner::emulator::Emulator::CpcSyntaxError(
            Default::default()
        ))
    }

    pub fn new_koncepcja_default() -> Self {
        Self::EmulatorProxy(cpclib_runner::runner::emulator::Emulator::Koncepcja(
            Default::default()
        ))
    }

    pub fn new_drawncpc_default() -> Self {
        Self::EmulatorProxy(cpclib_runner::runner::emulator::Emulator::DrawnCpc(
            Default::default()
        ))
    }

    pub fn new_tuxape_default() -> Self {
        Self::EmulatorProxy(cpclib_runner::runner::emulator::Emulator::TuxApe(
            Default::default()
        ))
    }

    pub fn new_1984_default() -> Self {
        Self::EmulatorProxy(cpclib_runner::runner::emulator::Emulator::Emulator1984(
            Default::default()
        ))
    }

    pub fn new_winape_default() -> Self {
        Self::EmulatorProxy(cpclib_runner::runner::emulator::Emulator::Winape(
            Default::default()
        ))
    }

    pub fn new_ace_default() -> Self {
        Self::EmulatorProxy(cpclib_runner::runner::emulator::Emulator::Ace(
            Default::default()
        ))
    }

    pub fn new_cpcec_default() -> Self {
        Self::EmulatorProxy(cpclib_runner::runner::emulator::Emulator::Cpcec(
            Default::default()
        ))
    }

    pub fn new_amspirit_default() -> Self {
        Self::EmulatorProxy(cpclib_runner::runner::emulator::Emulator::Amspirit(
            Default::default()
        ))
    }

    /// The portable AMSpiriT build - a separate emulator, not a variant.
    pub fn new_amspiritlite_default() -> Self {
        Self::EmulatorProxy(cpclib_runner::runner::emulator::Emulator::AmspiritLite(
            Default::default()
        ))
    }

    pub fn new_sugarbox_default() -> Self {
        Self::EmulatorProxy(cpclib_runner::runner::emulator::Emulator::SugarBoxV2(
            Default::default()
        ))
    }

    pub fn new_facade() -> Self {
        Self::EmulatorFacade
    }

    /// Returns all emulator variants for testing
    pub fn all() -> impl Iterator<Item = Self> {
        [
            Self::new_ace_default(),
            Self::new_winape_default(),
            Self::new_cpcec_default(),
            Self::new_amspirit_default(),
            Self::new_sugarbox_default(),
            Self::new_cpcemupower_default(),
            Self::new_cpcemu_default(),
            Self::new_capriceforever_default(),
            Self::new_cadence_default(),
            Self::new_cpcsyntaxerror_default(),
            Self::new_bemu_default(),
            Self::new_koncepcja_default(),
            Self::new_drawncpc_default(),
            Self::new_tuxape_default(),
            Self::new_1984_default(),
            Self::new_retrovm_default(),
            Self::new_facade()
        ]
        .into_iter()
    }
}
