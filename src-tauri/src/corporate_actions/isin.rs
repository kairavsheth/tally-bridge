//! ISIN validation: 2-letter country code, 9 alphanumerics, and a Luhn check
//! digit over the letters-as-numbers expansion (ISO 6166). A malformed ISIN on
//! an imported trade is skipped before it's looked up in the exchanges' lists
//! to fill a stock item's tickers.

/// Why an ISIN is invalid, or `None` when it is a well-formed ISIN.
pub fn problem(isin: &str) -> Option<&'static str> {
    let b = isin.as_bytes();
    if b.len() != 12 {
        return Some("an ISIN has 12 characters");
    }
    if !b[..2].iter().all(u8::is_ascii_uppercase) {
        return Some("an ISIN starts with a 2-letter country code");
    }
    if !b[2..11].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
        return Some("an ISIN has 9 letters/digits after the country code");
    }
    if !b[11].is_ascii_digit() {
        return Some("an ISIN ends with a check digit");
    }
    if check_digit(&isin[..11]) != (b[11] - b'0') {
        return Some("the check digit doesn't match (mistyped?)");
    }
    None
}

pub fn is_valid(isin: &str) -> bool {
    problem(isin).is_none()
}

/// The Luhn check digit of the first 11 characters (letters A=10 … Z=35).
fn check_digit(body: &str) -> u8 {
    let digits: Vec<u8> = body
        .bytes()
        .flat_map(|c| {
            let v = if c.is_ascii_digit() { (c - b'0') as u32 } else { (c - b'A') as u32 + 10 };
            v.to_string().into_bytes().into_iter().map(|d| d - b'0')
        })
        .collect();
    // Double every second digit counting from the right (the rightmost first).
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &d)| {
            let d = d as u32;
            if i % 2 == 0 {
                let x = d * 2;
                x / 10 + x % 10
            } else {
                d
            }
        })
        .sum();
    ((10 - sum % 10) % 10) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_isins_validate() {
        for i in ["INE002A01018", "INE062A01020", "INE154A01025", "INF204KB17I5", "US0378331005", "INE0N6U01018"] {
            assert!(is_valid(i), "{i}: {:?}", problem(i));
        }
    }

    #[test]
    fn typos_are_caught() {
        assert!(problem("INE002A01019").unwrap().contains("check digit"));
        assert!(problem("INE002A0101").is_some());
        assert!(problem("1NE002A01018").is_some());
    }
}
