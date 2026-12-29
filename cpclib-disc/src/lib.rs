
use cpclib_common::camino::Utf8Path;
use disc::Disc;

use crate::edsk::Head;

/// Utility function to build a DSK thanks to a format description
pub mod builder;
/// Parser of the format description
pub mod cfg;
pub mod disc;
/// EDSK File format
pub mod edsk;

/// HFE File format
#[cfg(feature = "hfe")]
pub mod hfe;

#[cfg(feature = "hfe")]
use hxcfe::{Hxcfe, ImageFormat};

use crate::edsk::ExtendedDsk;
#[cfg(feature = "hfe")]
use crate::hfe::Hfe;

pub enum AnyDisc {
    Edsk(ExtendedDsk),
    #[cfg(feature = "hfe")]
    Hfe(Hfe)
}

impl From<ExtendedDsk> for AnyDisc {
    fn from(value: ExtendedDsk) -> Self {
        Self::Edsk(value)
    }
}

#[cfg(feature = "hfe")]
impl From<Hfe> for AnyDisc {
    fn from(value: Hfe) -> Self {
        Self::Hfe(value)
    }
}

impl Default for AnyDisc {
    #[cfg(feature = "hfe")]
    fn default() -> Self {
        Hfe::default().into()
    }

    #[cfg(not(feature = "hfe"))]
    fn default() -> Self {
        ExtendedDsk::default().into()
    }
}

/// True when `path` is a DSK file (standard or extended) of two sides
#[cfg(feature = "hfe")]
fn is_double_sided_dsk(path: &Utf8Path) -> bool {
    use std::io::Read as _;

    let is_dsk = path
        .extension()
        .map(|ext| ext.eq_ignore_ascii_case("dsk") || ext.eq_ignore_ascii_case("edsk"))
        .unwrap_or(false);
    if !is_dsk {
        return false;
    }

    // the disc information block: "MV - CPC" or "EXTENDED", the number of
    // sides at &31
    let mut header = [0u8; 0x32];
    match fs_err::File::open(path).and_then(|mut f| f.read_exact(&mut header)) {
        Ok(()) => {
            (header.starts_with(b"MV - CPC") || header.starts_with(b"EXTENDED"))
                && header[0x31] == 2
        },
        Err(_) => false
    }
}

impl Disc for AnyDisc {
    delegate::delegate! {
        to match self {
            AnyDisc::Edsk(disc) => disc,
            #[cfg(feature="hfe")]
            AnyDisc::Hfe(disc) => disc,
        } {
            fn next_position(&self, head: u8, track: u8, sector: u8) -> Option<(u8, u8, u8)>;
            fn save<P>(&self, path: P) -> Result<(), String> where P: AsRef<Utf8Path> ;
            fn global_min_sector<S: Into<Head>>(&self, side: S) -> Option<u8>;
            fn track_min_sector<S: Into<Head>>(&self, side: S, track: u8) -> Option<u8>;
            fn nb_tracks_per_head(&self) -> u8;
            fn sector_read_bytes<S: Into<Head>>(
                &self,
                head: S,
                track: u8,
                sector_id: u8
            ) -> Option<Vec<u8>>;
            fn sector_write_bytes<S: Into<Head>>(
                &mut self,
                head: S,
                track: u8,
                sector_id: u8,
                bytes: &[u8]
            ) -> Result<(), String>;
        }
    }

    #[cfg(feature = "hfe")]
    fn open<P>(path: P) -> Result<Self, String>
    where
        Self: Sized,
        P: AsRef<Utf8Path>
    {
        // let path = path.as_ref();
        // if path
        //    .extension()
        //    .map(|ext| ext.eq_ignore_ascii_case("hfe"))
        //    .unwrap_or(false)
        //{
        // A double sided DSK is handled without hxcfe, which selects the
        // sectors of the second side with the head number of their ID: on
        // the discs made of two AMSDOS sides (the disc is turned over, or
        // the side selected with a switch) this number is 0 on both sides,
        // and anything written to the side 1 would land on the side 0.
        if is_double_sided_dsk(path.as_ref()) {
            return ExtendedDsk::open(path).map(|d| d.into());
        }
        Hfe::open(path).map(|d| d.into())
        //}
        // else {
        //    ExtendedDsk::open(path).map(|d| d.into())
        // }
    }

    #[cfg(not(feature = "hfe"))]
    fn open<P>(path: P) -> Result<Self, String>
    where
        Self: Sized,
        P: AsRef<Utf8Path>
    {
        let path = path.as_ref();
        if path
            .extension()
            .map(|ext| ext.eq_ignore_ascii_case("hfe"))
            .unwrap_or(false)
        {
            return Err("HFE support is not enabled. Rebuild with --features hfe".to_string());
        }
        ExtendedDsk::open(path).map(|d| d.into())
    }
}

pub mod built_info {
    include!(concat!(env!("OUT_DIR"), "/built.rs"));
}

#[inline]
pub fn new_disc<P: AsRef<Utf8Path>>(path: Option<P>) -> AnyDisc {
    // Check the file extension to determine which format to use
    if let Some(_p) = path {
        #[cfg(feature = "hfe")]
        {
            let path_str = _p.as_ref().as_str().to_lowercase();
            if path_str.ends_with(".hfe") {
                return Hfe::default().into();
            }
        }
        // Default to EDSK for .dsk, .edsk, or if no extension matches
        return ExtendedDsk::default().into();
    }
    // If no path provided, use default behavior
    AnyDisc::default()
}

/// Build an empty double sided disc (two standard AMSDOS sides, each with
/// its own catalog) of the kind that fits the extension of `path`.
pub fn new_double_sided_disc<P: AsRef<Utf8Path>>(path: Option<P>) -> Result<AnyDisc, String> {
    if let Some(p) = &path
        && p.as_ref().as_str().to_lowercase().ends_with(".hfe")
    {
        return Err(format!(
            "{}: the creation of a double sided HFE is not handled, use a DSK",
            p.as_ref()
        ));
    }
    Ok(crate::builder::double_head_data42_dsk().into())
}

/// Open the disc `path`, or build an empty one when it does not exist: a
/// double sided one if `double_sided` is set, a single sided one otherwise.
/// An existing disc is given as it is, whatever is `double_sided`: check
/// with [`AnyDisc::nb_heads`].
pub fn open_or_create_disc<P: AsRef<Utf8Path>>(
    path: P,
    double_sided: bool
) -> Result<AnyDisc, String> {
    let path = path.as_ref();
    if !path.exists() && double_sided {
        new_double_sided_disc(Some(path))
    }
    else {
        open_disc(path, false)
    }
}

impl AnyDisc {
    /// The number of sides of the disc
    pub fn nb_heads(&self) -> u8 {
        match self {
            AnyDisc::Edsk(edsk) => edsk.nb_heads(),
            #[cfg(feature = "hfe")]
            AnyDisc::Hfe(hfe) => hfe.nb_heads()
        }
    }

    /// Returns `side` (0 or 1) as a head of this disc, or an error message
    /// when the disc has no such side
    pub fn head_for_side(&self, side: u8) -> Result<Head, String> {
        match side {
            0 => Ok(Head::A),
            1 if self.nb_heads() == 2 => Ok(Head::B),
            1 => Err("the disc is single sided: it has no side 1".to_owned()),
            _ => Err(format!("{side} is not a side: 0 or 1 expected"))
        }
    }
}

#[inline]
pub fn open_disc<P: AsRef<Utf8Path>>(path: P, fail_if_missing: bool) -> Result<AnyDisc, String> {
    let path = path.as_ref();
    if !path.exists() {
        if fail_if_missing {
            return Err(format!("{} does not exists", path));
        }
        else {
            return Ok(new_disc(Some(path)));
        }
    }

    AnyDisc::open(path).map_err(|e| format!("Error while loading {e}"))
}

#[cfg(feature = "hfe")]
pub fn convert_dsk_to_hfe<P: AsRef<Utf8Path>>(dsk_path: P, hfe_path: P) -> Result<(), String> {
    let hxc = Hxcfe::get();
    let format = ImageFormat::from_str("HFE").expect("HFE format should be supported");
    let img = hxc
        .load(dsk_path.as_ref())
        .map_err(|e| format!("Error loading DSK: {e}"))?;
    img.save(hfe_path.as_ref(), format)
        .map_err(|e| format!("Error saving HFE: {e}"))?;
    Ok(())
}

#[cfg(feature = "hfe")]
pub fn convert_hfe_to_dsk<P: AsRef<Utf8Path>>(hfe_path: P, dsk_path: P) -> Result<(), String> {
    let hxc = Hxcfe::get();
    let format =
        ImageFormat::from_str("AMSTRADCPC_DSK").expect("AMSTRADCPC_DSK format should be supported");
    let img = hxc
        .load(hfe_path.as_ref())
        .map_err(|e| format!("Error loading HFE: {e}"))?;
    img.save(dsk_path.as_ref(), format)
        .map_err(|e| format!("Error saving DSK: {e}"))?;
    Ok(())
}
