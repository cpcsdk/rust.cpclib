//! What AMSDOS adds to a disc.

use cpclib_disc::disc::Disc;
use cpclib_disc::edsk::Head;

use crate::{
    AmsdosAddBehavior, AmsdosError, AmsdosFile, AmsdosFileName, AmsdosManagerMut,
    AmsdosManagerNonMut
};

/// Every [`Disc`] holds AMSDOS files
pub trait AmsdosDisc: Disc + Sized {
    /// Add the file where it is possible with respect to amsdos format
    fn add_amsdos_file<H: Into<Head>>(
        &mut self,
        file: &AmsdosFile,
        head: H,
        system: bool,
        read_only: bool,
        behavior: AmsdosAddBehavior
    ) -> Result<(), AmsdosError>
    {
        let fname = file.amsdos_filename().unwrap()?;
        if !fname.is_valid() {
            return Err(AmsdosError::WrongFileName {
                msg: fname.filename()
            });
        }

        let mut manager = AmsdosManagerMut::new_from_disc(self, head);

        manager.add_file(file, None, system, read_only, behavior)?;

        Ok(())
    }

    fn add_ascii_file<H: Into<Head>>(
        &mut self,
        file: &AmsdosFile,
        fname: &AmsdosFileName,
        head: H,
        system: bool,
        read_only: bool,
        behavior: AmsdosAddBehavior
    ) -> Result<(), AmsdosError>
    {
        if !fname.is_valid() {
            return Err(AmsdosError::WrongFileName {
                msg: fname.filename()
            });
        }

        let mut manager = AmsdosManagerMut::new_from_disc(self, head);

        manager.add_file(file, Some(fname), system, read_only, behavior)?;

        Ok(())
    }

    fn get_amsdos_file<H: Into<Head>, F: Into<AmsdosFileName>>(
        &self,
        head: H,
        filename: F
    ) -> Result<Option<AmsdosFile>, AmsdosError>
    {
        let filename: AmsdosFileName = filename.into();

        if !filename.is_valid() {
            Err(AmsdosError::WrongFileName {
                msg: format!("Invalid filename. {filename:?}")
            })
        }
        else {
            let manager = AmsdosManagerNonMut::new_from_disc(self, head);

            manager.get_file(filename)
        }
    }
}

impl<D: Disc> AmsdosDisc for D {}
