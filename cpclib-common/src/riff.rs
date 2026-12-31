use std::fmt::Display;
use std::io::Write;
use std::ops::Deref;

#[derive(Clone, Debug, PartialEq, PartialOrd, Ord, Eq)]
pub struct RiffCode(pub(crate) [u8; 4]);

impl Deref for RiffCode {
    type Target = [u8; 4];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<[u8; 4]> for RiffCode {
    fn from(value: [u8; 4]) -> Self {
        RiffCode::new(value)
    }
}

impl From<&[u8]> for RiffCode {
    fn from(value: &[u8]) -> Self {
        assert_eq!(value.len(), 4);
        RiffCode::new([value[0], value[1], value[2], value[3]])
    }
}

impl From<&str> for RiffCode {
    fn from(value: &str) -> Self {
        let code = &value.as_bytes()[..4];
        RiffCode::new([code[0], code[1], code[2], code[3]])
    }
}

impl Display for RiffCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}{}{}{}",
            self.0[0] as char, self.0[1] as char, self.0[2] as char, self.0[3] as char
        )
    }
}
impl RiffCode {
    pub const fn new(value: [u8; 4]) -> Self {
        Self(value)
    }

    pub fn as_str(&self) -> &str {
        unsafe { std::str::from_utf8_unchecked(&self.0) }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RiffLen(pub(crate) [u8; 4]);

impl Deref for RiffLen {
    type Target = [u8; 4];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<&[u8]> for RiffLen {
    fn from(value: &[u8]) -> Self {
        assert_eq!(4, value.len());
        Self([value[0], value[1], value[2], value[3]])
    }
}

impl From<u32> for RiffLen {
    fn from(mut size: u32) -> Self {
        let mut array = [0, 0, 0, 0];

        for item in &mut array {
            *item = (size % 256) as u8;
            size /= 256;
        }

        Self(array)
    }
}

impl From<usize> for RiffLen {
    fn from(value: usize) -> Self {
        Self::from(value as u32)
    }
}

impl From<&RiffLen> for u32 {
    fn from(val: &RiffLen) -> Self {
        let mut size = 0;
        for byte in val.0.iter().rev() {
            size = size * 256 + *byte as u32;
        }
        size
    }
}

impl From<&RiffLen> for usize {
    fn from(val: &RiffLen) -> Self {
        let size: u32 = val.into();
        size as _
    }
}

impl RiffLen {
    pub fn increment(&self) -> Self {
        let size: u32 = self.into();
        Self::from(size + 1)
    }

    pub fn add(&self, value: usize) -> Self {
        let size: u32 = self.into();
        Self::from(size + value as u32)
    }

    pub fn decrement(&self) -> Self {
        let size: u32 = self.into();
        Self::from(size - 1)
    }

    pub fn value(&self) -> u32 {
        self.into()
    }
}

#[derive(Clone, Debug)]
/// Raw chunk data.
#[derive(PartialEq)]
pub struct RiffChunk {
    /// Identifier of the chunk
    ckid: RiffCode,
    /// Length of the chunk (always data.len())
    cksz: RiffLen,
    /// Content of the chunk (size included)
    data: Vec<u8>
}

#[allow(missing_docs)]
impl RiffChunk {
    pub fn write_all<B: Write>(&self, buffer: &mut B) -> Result<(), std::io::Error> {
        buffer.write_all(self.code().deref())?;
        buffer.write_all(self.len().deref())?;
        buffer.write_all(self.data())?;

        Ok(())
    }

    /// The chunk at the start of `file_content`, taken out of it. Panics when the bytes are not a
    /// whole chunk: [`Self::try_from_buffer`] says so instead.
    pub fn from_buffer(file_content: &mut Vec<u8>) -> Self {
        Self::try_from_buffer(file_content).unwrap()
    }

    /// The chunk at the start of `file_content`, taken out of it, or why the bytes are not a whole
    /// chunk (a header or data cut short: a truncated file). `file_content` is left as it was then.
    pub fn try_from_buffer(file_content: &mut Vec<u8>) -> Result<Self, String> {
        let (ckid, data, _) = Self::split(file_content)?;
        let (cksz, data) = (RiffLen::from(data.len()), data.to_vec());
        file_content.drain(0..8 + data.len());
        Ok(Self { ckid, cksz, data })
    }

    /// The code and the data of the chunk at the start of `data`, and what follows it: RIFF pads
    /// one of odd size to an even one. An error when the bytes are not a whole chunk.
    pub fn split(data: &[u8]) -> Result<(RiffCode, &[u8], &[u8]), String> {
        let Some((header, content)) = data.split_at_checked(8)
        else {
            return Err(format!(
                "a RIFF chunk header cut short ({} bytes instead of 8)",
                data.len()
            ));
        };
        let code: RiffCode = header[..4].into();
        let size = RiffLen::from(&header[4..]).value() as usize;
        let Some((chunk, rest)) = content.split_at_checked(size)
        else {
            return Err(format!(
                "the RIFF chunk {code} cut short ({} bytes instead of {size})",
                content.len()
            ));
        };
        Ok((code, chunk, rest.get(size % 2..).unwrap_or(&[])))
    }

    /// The chunks of `data`, one after the other, each as its code and its data. One that is cut
    /// short ends them with an error.
    pub fn split_all(mut data: &[u8]) -> impl Iterator<Item = Result<(RiffCode, &[u8]), String>> {
        std::iter::from_fn(move || {
            if data.is_empty() {
                return None;
            }
            let chunk = Self::split(data);
            data = chunk.as_ref().map_or(&[], |(_, _, rest)| rest);
            Some(chunk.map(|(code, content, _)| (code, content)))
        })
    }

    /// The chunk `code` made of `head`, then of other chunks, each padded to an even size as RIFF
    /// asks.
    pub fn nest<C: Into<RiffCode>>(
        code: C,
        head: &[u8],
        chunks: impl IntoIterator<Item = RiffChunk>
    ) -> Self {
        let mut data = head.to_vec();
        for chunk in chunks {
            chunk.write_all(&mut data).expect("a write in memory");
            if chunk.data.len() % 2 == 1 {
                data.push(0);
            }
        }
        Self::new(code, data)
    }

    pub fn new<C: Into<RiffCode>>(code: C, data: Vec<u8>) -> Self {
        Self {
            ckid: code.into(),
            cksz: data.len().into(),
            data
        }
    }

    pub fn code(&self) -> &RiffCode {
        &(self.ckid)
    }

    pub fn len(&self) -> &RiffLen {
        &self.cksz
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    // todo increase the size
    pub fn add_bytes(&mut self, data: &[u8]) {
        self.data.extend_from_slice(data);
        self.update_cksz();
    }

    pub fn set_byte(&mut self, address: u16, byte: u8) {
        self.data[address as usize] = byte;
    }

    fn update_cksz(&mut self) {
        self.cksz = self.data.len().into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_chunks_are_padded_and_read_again() {
        let inside = [
            RiffChunk::new("odd ", vec![1, 2, 3]),
            RiffChunk::new("even", vec![4, 5])
        ];
        let nested = RiffChunk::nest("RIFF", b"TEST", inside.clone());
        assert_eq!(
            nested.data(),
            b"TESTodd \x03\0\0\0\x01\x02\x03\0even\x02\0\0\0\x04\x05"
        );
        let read: Result<Vec<_>, _> = RiffChunk::split_all(&nested.data()[4..])
            .map(|chunk| chunk.map(|(code, data)| RiffChunk::new(code, data.to_vec())))
            .collect();
        assert_eq!(read.unwrap(), inside);

        let cut: Vec<_> = RiffChunk::split_all(&nested.data()[4..20]).collect();
        assert!(cut.len() == 2 && cut[0].is_ok() && cut[1].is_err());
    }
}
