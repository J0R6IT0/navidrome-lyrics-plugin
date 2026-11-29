use super::Result;
use extism_pdk::warn;
use nd_pdk::{host::config, lyrics::Error};
use std::{num::IntErrorKind, ops::RangeInclusive};

pub fn get_string(key: &str) -> Result<Option<String>> {
    Ok(get_raw_string(key)?.filter(|s| !s.trim().is_empty()))
}

/// Like [`get_string`], but keeps blank values.
pub fn get_raw_string(key: &str) -> Result<Option<String>> {
    config::get(key).map_err(|e| Error::new(e.to_string()))
}

pub fn get_bool(key: &str, default: bool) -> Result<bool> {
    Ok(get_parsed(key, "boolean", parse_bool)?.unwrap_or(default))
}

pub fn get_clamped_i64(key: &str, default: i64, range: RangeInclusive<i64>) -> Result<i64> {
    let raw = get_parsed(key, "integer", parse_i64)?.unwrap_or(default);
    let clamped = raw.clamp(*range.start(), *range.end());
    if clamped != raw {
        warn!("{key} {raw} is out of range, clamping to {clamped}");
    }

    Ok(clamped)
}

pub fn get_optional_i32(key: &str) -> Result<Option<i32>> {
    get_parsed(key, "32-bit integer", parse_i32)
}

pub fn get_parsed<T>(
    key: &str,
    kind: &str,
    parse: impl FnOnce(&str) -> Option<T>,
) -> Result<Option<T>> {
    let Some(raw) = get_string(key)? else {
        return Ok(None);
    };

    let value = parse(&raw);
    if value.is_none() {
        warn!("{key} value '{raw}' is not a valid {kind}, ignoring it");
    }

    Ok(value)
}

fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

fn parse_i64(raw: &str) -> Option<i64> {
    match raw.trim().parse::<i64>() {
        Ok(value) => Some(value),
        Err(e) => match e.kind() {
            IntErrorKind::PosOverflow => Some(i64::MAX),
            IntErrorKind::NegOverflow => Some(i64::MIN),
            _ => None,
        },
    }
}

fn parse_i32(raw: &str) -> Option<i32> {
    i32::try_from(parse_i64(raw)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check_bool(raw: &str, expected: Option<bool>) {
        assert_eq!(parse_bool(raw), expected, "boolean from {raw:?}");
    }

    #[track_caller]
    fn check_i64(raw: &str, expected: Option<i64>) {
        assert_eq!(parse_i64(raw), expected, "integer from {raw:?}");
    }

    #[track_caller]
    fn check_i32(raw: &str, expected: Option<i32>) {
        assert_eq!(parse_i32(raw), expected, "32-bit integer from {raw:?}");
    }

    #[test]
    fn booleans_are_true_false_1_or_0() {
        check_bool("true", Some(true));
        check_bool("1", Some(true));
        check_bool("false", Some(false));
        check_bool("0", Some(false));
    }

    #[test]
    fn booleans_ignore_case_and_padding() {
        check_bool(" True ", Some(true));
        check_bool("FALSE", Some(false));
    }

    #[test]
    fn other_words_are_not_booleans() {
        for raw in ["yes", "no", "abc", "", "  "] {
            check_bool(raw, None);
        }
    }

    #[test]
    fn integers_ignore_padding() {
        check_i64("336", Some(336));
        check_i64(" 24 ", Some(24));
        check_i64("\t-5\n", Some(-5));
        check_i32(" 42 ", Some(42));
    }

    #[test]
    fn integers_saturate_on_overflow() {
        check_i64("9223372036854775807", Some(i64::MAX));
        check_i64("10000000000000000000000000", Some(i64::MAX));
        check_i64("-9223372036854775808", Some(i64::MIN));
        check_i64("-10000000000000000000000000", Some(i64::MIN));
    }

    #[test]
    fn out_of_range_i32s_are_rejected() {
        check_i32("2147483647", Some(i32::MAX));
        check_i32("-2147483648", Some(i32::MIN));
        check_i32("2147483648", None);
        check_i32("-2147483649", None);
        check_i32("10000000000000000000000000", None);
    }

    #[test]
    fn non_integers_are_rejected() {
        for raw in ["abc", "", "  ", "12x", "1.5"] {
            check_i64(raw, None);
            check_i32(raw, None);
        }
    }
}
