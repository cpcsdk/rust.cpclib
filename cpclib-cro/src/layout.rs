//! The groups of a CRO one after the other in the memory of a board, and the window a machine sees
//! through its cartridge port.

use crate::{Cro, PAGE};

/// Where a group is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacedGroup {
    pub number: u32,
    /// The address of its page 0.
    pub base: u32,
    pub mask: u32
}

/// The memory of a board that holds a whole CRO: a page no ROM is in reads 0.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub groups: Vec<PlacedGroup>,
    pub memory: Vec<u8>
}

impl Layout {
    /// Each group after the last page of the one before it. An error when the CRO needs more than
    /// `capacity` bytes: nothing is left out silently.
    pub fn new(cro: &Cro, capacity: usize) -> Result<Self, String> {
        let mut layout = Self {
            groups: Vec::new(),
            memory: Vec::new()
        };
        for group in &cro.groups {
            let base = layout.memory.len();
            let end = group.span().saturating_mul(PAGE as u64) + base as u64;
            if end > capacity as u64 {
                return Err(format!(
                    "the CRO needs {} KB up to its group {}, out of {}",
                    end >> 10,
                    group.number,
                    capacity >> 10
                ));
            }
            layout.memory.resize(end as usize, 0);
            for (page, data) in group.pages()? {
                let at = base + page as usize * PAGE;
                layout.memory[at..at + data.len()].copy_from_slice(data);
            }
            layout.groups.push(PlacedGroup {
                number: group.number,
                base: base as u32,
                mask: group.mask
            });
        }
        Ok(layout)
    }

    /// The window on the group to start with.
    pub fn window(&self) -> Window {
        let first = self.groups.iter().find(|group| group.number == 0);
        match first.or_else(|| self.groups.first()) {
            Some(group) => {
                Window {
                    group: *group,
                    status: Status::Ok
                }
            },
            None => {
                Window {
                    group: PlacedGroup {
                        number: 0,
                        base: 0,
                        mask: 0
                    },
                    status: Status::NoCro
                }
            },
        }
    }
}

/// The answer to the last command given to the board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Status {
    Ok = 0,
    /// No group of that number: the one selected stays.
    UnknownGroup = 1,
    NoCro = 2
}

/// What the machine sees of a [`Layout`]: one group, from its page 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub group: PlacedGroup,
    pub status: Status
}

impl Window {
    /// The byte the machine reads at `address`.
    pub fn read(&self, layout: &Layout, address: u32) -> u8 {
        let at = u64::from(address & self.group.mask) + u64::from(self.group.base);
        layout.memory.get(at as usize).copied().unwrap_or(0)
    }

    /// Moves to the group `number`.
    pub fn select(&mut self, layout: &Layout, number: u32) {
        self.status = match layout.groups.iter().find(|group| group.number == number) {
            Some(group) => {
                self.group = *group;
                Status::Ok
            },
            None if layout.groups.is_empty() => Status::NoCro,
            None => Status::UnknownGroup
        };
    }
}
