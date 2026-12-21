use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Money {
    pub cents: i64,
}

impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let _ = f;
        todo!("format Money as $D.CC or -$D.CC")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_positive_zero_and_negative() {
        assert_eq!(Money { cents: 1234 }.to_string(), "$12.34");
        assert_eq!(Money { cents: 5 }.to_string(), "$0.05");
        assert_eq!(Money { cents: 0 }.to_string(), "$0.00");
        assert_eq!(Money { cents: -905 }.to_string(), "-$9.05");
    }
}
