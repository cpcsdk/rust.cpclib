//! A file of the host with, or without, its AMSDOS header.

use std::collections::VecDeque;

use cpclib_common::camino::Utf8Path;

use crate::{AmsdosError, AmsdosHeader};

/// Open the file and remove the header if any
pub fn read<P: AsRef<Utf8Path>>(p: P) -> Result<(VecDeque<u8>, Option<AmsdosHeader>), AmsdosError> {
    let data = fs_err::read(p.as_ref()).map_err(|e| AmsdosError::IO(e.to_string()))?;

    Ok(split_header(data))
}

/// Extract the header from binary data
pub fn split_header<D: Into<VecDeque<u8>>>(data: D) -> (VecDeque<u8>, Option<AmsdosHeader>) {
    let mut data = data.into();

    // get a slice on the data to ease its cut
    let header = if data.len() >= 128 {
        // by construction there is only one slice
        let header = AmsdosHeader::from_buffer(data.as_slices().0);

        if header.represent_a_valid_file() {
            data.drain(..128);
            Some(header)
        }
        else {
            None
        }
    }
    else {
        None
    };

    (data, header)
}
