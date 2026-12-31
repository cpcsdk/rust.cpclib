//! The machines a group is meant for.

use std::fmt::{self, Display};
use std::ops::BitOr;
use std::str::FromStr;

/// A set of machines, each a bit: those of the "CPC type" of a snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Machines(u32);

impl Machines {
    pub const CPC464: Self = Self(1 << 0);
    pub const CPC464_PLUS: Self = Self(1 << 5);
    pub const CPC6128: Self = Self(1 << 2);
    pub const CPC6128_PLUS: Self = Self(1 << 4);
    pub const CPC664: Self = Self(1 << 1);
    pub const GX4000: Self = Self(1 << 6);
    /// Every machine, the most capable first ("who can do more can do less").
    pub const PREFERRED: [(Self, &'static str); 6] = [
        (Self::CPC6128_PLUS, "6128+"),
        (Self::CPC6128, "6128"),
        (Self::CPC464_PLUS, "464+"),
        (Self::CPC664, "664"),
        (Self::CPC464, "464"),
        (Self::GX4000, "GX4000")
    ];

    /// Whether one of `other` is in it.
    pub fn has(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// Whether it says no machine this crate knows.
    pub fn is_empty(self) -> bool {
        self.preferred().is_none()
    }

    /// The most capable of its machines.
    pub fn preferred(self) -> Option<Self> {
        self.each().next().map(|(machine, _)| machine)
    }

    fn each(self) -> impl Iterator<Item = (Self, &'static str)> {
        Self::PREFERRED
            .into_iter()
            .filter(move |(machine, _)| self.has(*machine))
    }
}

impl From<u32> for Machines {
    fn from(bits: u32) -> Self {
        Self(bits)
    }
}

impl From<Machines> for u32 {
    fn from(machines: Machines) -> Self {
        machines.0
    }
}

impl BitOr for Machines {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl Display for Machines {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (rank, (_, name)) in self.each().enumerate() {
            write!(f, "{}{name}", if rank == 0 { "" } else { ", " })?;
        }
        Ok(())
    }
}

impl FromStr for Machines {
    type Err = String;

    /// `464`, `664`, `6128`, `464+`, `6128+` or `GX4000`; several are separated by commas.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.split(',').try_fold(Self::default(), |all, name| {
            let name = name.trim();
            Self::PREFERRED
                .into_iter()
                .find(|(_, known)| known.eq_ignore_ascii_case(name))
                .map(|(machine, _)| all | machine)
                .ok_or_else(|| format!("{name}: 464, 664, 6128, 464+, 6128+ or GX4000 is expected"))
        })
    }
}
