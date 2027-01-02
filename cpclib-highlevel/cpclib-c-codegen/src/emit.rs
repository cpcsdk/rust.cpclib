use std::fmt::Write;

/// The text being written
#[derive(Default, Debug)]
pub(crate) struct Emitter {
    pub text: String
}

impl Emitter {
    pub fn op(&mut self, op: impl AsRef<str>) {
        let _ = writeln!(self.text, "    {}", op.as_ref());
    }

    pub fn raw(&mut self, line: impl AsRef<str>) {
        self.text.push_str(line.as_ref());
        self.text.push('\n');
    }
}

/// A symbol, moved
pub(crate) fn address(sym: &str, offset: i32) -> String {
    match offset {
        0 => sym.to_owned(),
        o if o > 0 => format!("{sym}+{o}"),
        o => format!("{sym}-{}", -o)
    }
}
