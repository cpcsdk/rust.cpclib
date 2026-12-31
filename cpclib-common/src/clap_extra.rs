use std::str::FromStr;

use camino::Utf8PathBuf;
use winnow::Parser;
use winnow::error::ContextError;

use crate::parse_value;

pub const fn utf8pathbuf_value_parser(
    must_exist: bool
) -> impl for<'a> Fn(&'a str) -> Result<Utf8PathBuf, String> {
    move |p: &str| {
        match Utf8PathBuf::from_str(p) {
            Ok(p) => {
                if !must_exist || p.exists() {
                    Ok(p)
                }
                else {
                    Err(format!("{p} does not exists"))
                }
            },
            Err(_) => Err(format!("{p} is not a valid filename."))
        }
    }
}

pub fn existing_utf8pathbuf_value_parser(p: &str) -> Result<Utf8PathBuf, String> {
    let must_exist = true;
    match Utf8PathBuf::from_str(p) {
        Ok(p) => {
            if !must_exist || p.exists() {
                Ok(p)
            }
            else {
                Err(format!("{p} does not exists"))
            }
        },
        Err(_) => Err(format!("{p} is not a valid filename."))
    }
}

pub fn clap_parse_any_positive_number(arg: &str) -> Result<u32, String> {
    parse_value::<_, ContextError>
        .parse(arg.as_bytes())
        .map_err(|e| format!("Error when parsing the number. {e}"))
}

/// A number of any type, written as `clap_parse_any_positive_number` reads them.
pub fn clap_parse_number<T: TryFrom<u32>>(arg: &str) -> Result<T, String> {
    let number = clap_parse_any_positive_number(arg)?;
    T::try_from(number).map_err(|_| {
        format!(
            "{number} is too big (maximum: {})",
            u64::MAX >> (64 - 8 * size_of::<T>())
        )
    })
}

#[cfg(test)]
mod tests {
    use super::clap_parse_number;

    #[test]
    fn numbers_have_a_prefix_and_a_size() {
        assert_eq!(clap_parse_number::<u8>("0x1F"), Ok(31));
        assert_eq!(clap_parse_number::<u8>("007"), Ok(7));
        assert_eq!(clap_parse_number::<u16>("&C000"), Ok(0xC000));
        assert_eq!(
            clap_parse_number::<u8>("256"),
            Err("256 is too big (maximum: 255)".to_string())
        );
        assert!(clap_parse_number::<u8>("ten").is_err());
    }
}
