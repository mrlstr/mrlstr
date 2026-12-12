//! Base-62 lexicographic fractional ordering without renumbering existing Items.
use crate::Error;
const DIGITS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

pub(crate) fn validate(key: &str) -> Result<(), Error> {
    if key.is_empty() || !key.bytes().all(|byte| DIGITS.contains(&byte)) {
        return Err(Error::Validation(
            "fractional key must be nonempty base-62".into(),
        ));
    }
    Ok(())
}

/// Return a key strictly between bounds; absent bounds mean unbounded.
///
/// Adjacent finite strings such as `a` and `a0` have no base-62 midpoint.
///
/// # Errors
/// Returns [`Error::Validation`] for an empty or non-base-62 bound, bounds
/// that do not increase, bounds with no key between them, or an exhausted
/// append range.
pub fn between(before: Option<&str>, after: Option<&str>) -> Result<String, Error> {
    for key in before.into_iter().chain(after) {
        validate(key)?;
    }
    if before.zip(after).is_some_and(|(a, b)| a >= b) {
        return Err(Error::Validation("fractional bounds must increase".into()));
    }
    if after.is_none() {
        return append(before);
    }
    let mut lower = before.unwrap_or("").as_bytes();
    let mut upper = after.map(str::as_bytes);
    let mut result = String::new();
    loop {
        if upper == Some(b"".as_slice()) {
            return Err(Error::Validation("no fractional key between bounds".into()));
        }
        if lower.is_empty()
            && upper.is_some_and(|key| key.len() > 1 && key.iter().all(|byte| *byte == b'0'))
        {
            result.push('0');
            return Ok(result);
        }
        let low = lower
            .first()
            .and_then(|b| DIGITS.iter().position(|d| d == b))
            .unwrap_or(0);
        let high = upper
            .and_then(|s| s.first())
            .and_then(|b| DIGITS.iter().position(|d| d == b))
            .unwrap_or(62);
        if high > low + 1 {
            result.push(char::from(DIGITS[low + (high - low) / 2]));
            return Ok(result);
        }
        result.push(char::from(DIGITS[low]));
        lower = lower.get(1..).unwrap_or_default();
        upper = if low == high {
            upper.map(|s| &s[1..])
        } else {
            None
        };
    }
}

fn append(before: Option<&str>) -> Result<String, Error> {
    let Some(before) = before else {
        return Ok("a0".into());
    };
    let bytes = before.as_bytes();
    let prefix = bytes[0];
    if prefix.is_ascii_lowercase() && bytes.len() == usize::from(prefix - b'a') + 2 {
        let mut next = bytes.to_vec();
        for digit in next[1..].iter_mut().rev() {
            let index = DIGITS
                .iter()
                .position(|byte| byte == digit)
                .expect("validated base-62 key");
            if index < 61 {
                *digit = DIGITS[index + 1];
                return Ok(String::from_utf8(next).expect("base-62 is UTF-8"));
            }
            *digit = b'0';
        }
        if prefix == b'z' {
            return Err(Error::Validation(
                "fractional integer range exhausted".into(),
            ));
        }
        next[0] += 1;
        next.push(b'0');
        return Ok(String::from_utf8(next).expect("base-62 is UTF-8"));
    }
    Ok(format!("{before}V"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn append_increases_across_base62_carries() -> Result<(), Error> {
        assert_eq!(between(None, None)?, "a0");
        assert_eq!(between(Some("a0"), None)?, "a1");
        assert_eq!(between(Some("a9"), None)?, "aA");
        assert_eq!(between(Some("az"), None)?, "b00");
        assert_eq!(between(Some("bzz"), None)?, "c000");
        let mut key = "a0".to_owned();
        for _ in 0..10_000 {
            let next = between(Some(&key), None)?;
            assert!(next > key);
            assert!(next.len() <= 4);
            key = next;
        }
        Ok(())
    }
    #[test]
    fn prefix_bounds_use_a_shorter_upper_prefix_when_available() -> Result<(), Error> {
        assert_eq!(between(Some("a"), Some("a00"))?, "a0");
        assert_eq!(between(None, Some("00"))?, "0");
        assert!(between(Some("a0"), Some("a00")).is_err());
        Ok(())
    }

    #[test]
    fn repeated_midpoints_stay_between_bounds() -> Result<(), Error> {
        let mut upper = "a1".to_owned();
        for _ in 0..100 {
            let middle = between(Some("a0"), Some(&upper))?;
            assert!(middle.as_str() > "a0" && middle < upper);
            upper = middle;
        }
        assert!(between(Some("a"), Some("a0")).is_err());
        assert!(between(Some("a1"), Some("a0")).is_err());
        assert!(between(Some("!"), None).is_err());
        Ok(())
    }
}
