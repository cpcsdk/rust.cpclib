//! What a CRO holds, as text.

use std::fmt::{self, Display};

use crate::{Cro, Group, NO_MASK};

impl Display for Group {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Group {}", self.number)?;
        if !self.label.is_empty() {
            write!(f, ": {}", self.label)?;
        }
        let what = if self.is_cartridge() {
            "cartridge"
        }
        else {
            "set of ROMs"
        };
        write!(
            f,
            "\n  {what}, {} ROMs, {} pages",
            self.roms.len(),
            self.span()
        )?;
        if self.mask != NO_MASK {
            write!(f, ", mask &{:X}", self.mask)?;
        }
        if !self.machines.is_empty() {
            write!(f, ", for {}", self.machines)?;
        }
        writeln!(f)?;
        for (page, rom) in self.placed() {
            let kind = rom.kind.map_or("-".to_owned(), |kind| kind.to_string());
            let logical = rom
                .logical
                .map_or("-".to_owned(), |number| number.to_string());
            writeln!(
                f,
                "  page {page:3}  {kind:8}  number {logical:>3}  {:6} bytes  {}",
                rom.data.len(),
                rom.name
            )?;
        }
        Ok(())
    }
}

impl Display for Cro {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for group in &self.groups {
            write!(f, "{group}")?;
        }
        Ok(())
    }
}
