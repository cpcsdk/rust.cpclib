//! The online catalogues of Amstrad CPC / Amstrad Plus productions (Demozoo, Pouet, CPC Power,
//! CPCRulez, NVG) behind one trait ([`catalogue::Catalogue`]), with the HTTP client they share
//! ([`net`]), the secrets they need ([`secrets`]) and the way a link to a file is followed
//! ([`follow`]).

pub mod cache;
pub mod catalogue;
pub mod demozoo_api;
pub mod follow;
pub mod net;
pub mod nvg;
pub mod pouet_api;
pub mod power;
pub mod rulez;
pub mod secrets;
