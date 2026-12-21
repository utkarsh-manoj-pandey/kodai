#[derive(Debug, PartialEq, Eq)]
pub enum ParseError {
    InvalidInt,
}

pub fn parse_positive(raw: &str) -> Result<u32, ParseError> {
    let val: i32 = raw.trim().parse().map_err(|_| ParseError::InvalidInt)?;
    if val < 0 {
        panic!("negative value not allowed: {val}");
    }
    Ok(val as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_positive_and_errors_on_negative() {
        assert_eq!(parse_positive("42"), Ok(42));
        assert_eq!(parse_positive("abc"), Err(ParseError::InvalidInt));
        assert_eq!(parse_positive("-7"), Err(ParseError::NegativeValue(-7)));
    }
}
