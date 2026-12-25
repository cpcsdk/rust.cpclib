//! Token types of the CSL colours, indices of the server's shared legend
//! (see `basm::token`), and the keys a text can hold.

use cpclib_csl::SpecialKey;

pub(super) const TT_KEYWORD: u32 = 0; // instructions
pub(super) const TT_NUMBER: u32 = 5;
pub(super) const TT_STRING: u32 = 6;
pub(super) const TT_COMMENT: u32 = 7;
pub(super) const TT_ENUM_MEMBER: u32 = 9; // words an argument takes, `\(KEY)` escapes

/// Every key with a `\(KEY)` escape, the ones typed most first.
pub(super) const SPECIAL_KEYS: &[SpecialKey] = &[
    SpecialKey::Return,
    SpecialKey::Enter,
    SpecialKey::Esc,
    SpecialKey::Tab,
    SpecialKey::CapsLock,
    SpecialKey::Shift,
    SpecialKey::Ctrl,
    SpecialKey::Copy,
    SpecialKey::Clr,
    SpecialKey::Del,
    SpecialKey::ArrowUp,
    SpecialKey::ArrowDown,
    SpecialKey::ArrowLeft,
    SpecialKey::ArrowRight,
    SpecialKey::F0,
    SpecialKey::F1,
    SpecialKey::F2,
    SpecialKey::F3,
    SpecialKey::F4,
    SpecialKey::F5,
    SpecialKey::F6,
    SpecialKey::F7,
    SpecialKey::F8,
    SpecialKey::F9,
    SpecialKey::LeftBrace,
    SpecialKey::RightBrace,
    SpecialKey::Backslash,
    SpecialKey::Quote,
    SpecialKey::NoDelayNextKey
];
