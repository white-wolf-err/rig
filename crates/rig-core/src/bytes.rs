use std::fmt;

use rkyv::{Archive, Deserialize as RkyvDeserialize, Serialize as RkyvSerialize};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Exact byte count wrapper shared across backends, search filters, and UI formatting.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    Archive,
    RkyvSerialize,
    RkyvDeserialize,
)]
pub struct ByteSize(pub u64);

impl ByteSize {
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

impl fmt::Display for ByteSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&format_bytes_iec(*self))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ParseBytesError {
    #[error("empty byte size string")]
    Empty,
    #[error("negative byte sizes are not supported")]
    Negative,
    #[error("invalid numeric value in byte size: {0}")]
    InvalidNumber(String),
    #[error("unknown byte unit: {0}")]
    UnknownUnit(String),
    #[error("byte size overflows u64")]
    Overflow,
}

const KIB: u128 = 1024;
const MIB: u128 = 1024 * KIB;
const GIB: u128 = 1024 * MIB;
const TIB: u128 = 1024 * GIB;

const KB: u128 = 1000;
const MB: u128 = 1000 * KB;
const GB: u128 = 1000 * MB;
const TB: u128 = 1000 * GB;

fn unit_multiplier(unit_raw: &str) -> Result<u128, ParseBytesError> {
    let unit = unit_raw.trim();
    if unit.is_empty() {
        return Ok(1);
    }
    match unit.to_ascii_lowercase().as_str() {
        "b" => Ok(1),
        "k" | "kb" => Ok(KB),
        "m" | "mb" => Ok(MB),
        "g" | "gb" => Ok(GB),
        "t" | "tb" => Ok(TB),
        "ki" | "kib" => Ok(KIB),
        "mi" | "mib" => Ok(MIB),
        "gi" | "gib" => Ok(GIB),
        "ti" | "tib" => Ok(TIB),
        _ => Err(ParseBytesError::UnknownUnit(unit.to_owned())),
    }
}

/// Canonical byte-size parser distinguishing SI (`KB/MB/GB/TB` = 1000^n) from
/// IEC (`KiB/MiB/GiB/TiB` = 1024^n).
///
/// Uses fixed-point `u128` arithmetic so integer and decimal inputs never suffer
/// IEEE-754 precision loss.
pub fn parse_bytes(input: &str) -> Result<ByteSize, ParseBytesError> {
    let s = input.trim();
    if s.is_empty() {
        return Err(ParseBytesError::Empty);
    }
    if s.starts_with('-') {
        return Err(ParseBytesError::Negative);
    }

    let s = s.strip_prefix('+').unwrap_or(s).trim_start();
    let num_end = s
        .find(|c: char| !c.is_ascii_digit() && c != '.' && c != '_')
        .unwrap_or(s.len());

    let (num_part, unit_part) = s.split_at(num_end);
    if num_part.is_empty() {
        return Err(ParseBytesError::InvalidNumber(s.to_owned()));
    }

    let mult = unit_multiplier(unit_part)?;
    let cleaned: String = num_part.chars().filter(|&c| c != '_').collect();
    if cleaned.is_empty() {
        return Err(ParseBytesError::InvalidNumber(num_part.to_owned()));
    }

    if let Some((int_str, frac_str)) = cleaned.split_once('.') {
        if frac_str.contains('.')
            || (int_str.is_empty() && frac_str.is_empty())
            || (!int_str.is_empty() && !int_str.bytes().all(|b| b.is_ascii_digit()))
            || !frac_str.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(ParseBytesError::InvalidNumber(num_part.to_owned()));
        }

        let int_val: u128 = if int_str.is_empty() {
            0
        } else {
            int_str.parse().map_err(|_| ParseBytesError::Overflow)?
        };

        let int_bytes = int_val.checked_mul(mult).ok_or(ParseBytesError::Overflow)?;

        // Multiply the fractional digits right-to-left with exact base-10 carry.
        // Because `mult <= 1024^4 < 1.1e12`, `carry` stays strictly below `mult`
        // for any number of fractional digits — zero truncation and zero overflow.
        let mut carry: u128 = 0;
        let mut last_rem: u128 = 0;
        for b in frac_str.bytes().rev() {
            let v = carry + u128::from(b - b'0') * mult;
            last_rem = v % 10;
            carry = v / 10;
        }
        let frac_bytes = if last_rem >= 5 { carry + 1 } else { carry };

        let bytes = int_bytes
            .checked_add(frac_bytes)
            .ok_or(ParseBytesError::Overflow)?;
        let out = u64::try_from(bytes).map_err(|_| ParseBytesError::Overflow)?;
        Ok(ByteSize(out))
    } else {
        if !cleaned.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ParseBytesError::InvalidNumber(num_part.to_owned()));
        }
        let int_val: u128 = cleaned.parse().map_err(|_| ParseBytesError::Overflow)?;
        let bytes = int_val.checked_mul(mult).ok_or(ParseBytesError::Overflow)?;
        let out = u64::try_from(bytes).map_err(|_| ParseBytesError::Overflow)?;
        Ok(ByteSize(out))
    }
}

/// Formats `bytes` using IEC units (`1024^n`: `B`, `KiB`, `MiB`, `GiB`, `TiB`).
///
/// Uses carry-safe rounding so values never print as `1024.0 KiB`. At the largest unit
/// (`TiB`), values whose half-up rounding would exceed `u64::MAX` upon reparsing are
/// floored to one decimal place (e.g. `u64::MAX` formats as `16777215.9 TiB`).
#[must_use]
pub fn format_bytes_iec(bytes: ByteSize) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    format_with_units(bytes.0, &UNITS, 1024, true)
}

/// Formats `bytes` in compact SI notation (`1000^n`: `512B`, `6.4M`, `1.9G`),
/// matching [`parse_bytes`] where bare `K/M/G/T` denote SI powers of 1000.
///
/// Uses carry-safe rounding so values never print as `1000.0K`. At the largest unit
/// (`T`), values whose half-up rounding would exceed `u64::MAX` upon reparsing are
/// floored to one decimal place (e.g. `u64::MAX` formats as `18446744.0T`).
#[must_use]
pub fn format_bytes_compact(bytes: ByteSize) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    format_with_units(bytes.0, &UNITS, 1000, false)
}

fn format_with_units(bytes: u64, units: &[&str; 5], base: u64, spaced: bool) -> String {
    if bytes < base {
        return if spaced {
            format!("{bytes} {}", units[0])
        } else {
            format!("{bytes}{}", units[0])
        };
    }

    let base_u = u128::from(base);
    let bytes_u = u128::from(bytes);
    let mut idx = 1usize;
    let mut scale = base_u;
    let tenths = loop {
        // `base` is always even (1000 or 1024), so `scale / 2` is exact half-up rounding.
        let rounded = (bytes_u * 10 + scale / 2) / scale;
        if rounded >= base_u * 10 && idx + 1 < units.len() {
            idx += 1;
            scale *= base_u;
            continue;
        }
        // At max unit, floor if half-up rounding would produce a string exceeding `u64::MAX`
        // when fed back into `parse_bytes`.
        if idx + 1 == units.len() {
            let whole = rounded / 10;
            let frac = rounded % 10;
            let reparsed = whole * scale + (frac * scale + 5) / 10;
            if reparsed > u128::from(u64::MAX) {
                break (bytes_u * 10) / scale;
            }
        }
        break rounded;
    };

    let whole = tenths / 10;
    let frac = tenths % 10;
    if spaced {
        format!("{whole}.{frac} {}", units[idx])
    } else {
        format!("{whole}.{frac}{}", units[idx])
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn distinguishes_si_and_iec_units() {
        assert_eq!(parse_bytes("1 KB").unwrap(), ByteSize(1000));
        assert_eq!(parse_bytes("1 KiB").unwrap(), ByteSize(1024));
        assert_eq!(parse_bytes("1 MB").unwrap(), ByteSize(1_000_000));
        assert_eq!(parse_bytes("1 MiB").unwrap(), ByteSize(1_048_576));
        assert_eq!(parse_bytes("1.5 KiB").unwrap(), ByteSize(1536));
        assert_eq!(parse_bytes("1.5 KB").unwrap(), ByteSize(1500));
        assert_eq!(parse_bytes("0 B").unwrap(), ByteSize(0));
        assert_eq!(parse_bytes("512").unwrap(), ByteSize(512));
    }

    #[test]
    fn rejects_invalid_inputs() {
        assert!(matches!(parse_bytes(""), Err(ParseBytesError::Empty)));
        assert!(matches!(
            parse_bytes("-5 MiB"),
            Err(ParseBytesError::Negative)
        ));
        assert!(matches!(
            parse_bytes("10 ZB"),
            Err(ParseBytesError::UnknownUnit(_))
        ));
        assert!(matches!(
            parse_bytes("1.2.3 MiB"),
            Err(ParseBytesError::InvalidNumber(_))
        ));
        assert!(matches!(
            parse_bytes("99999999999999 TiB"),
            Err(ParseBytesError::Overflow)
        ));
        assert!(matches!(
            parse_bytes("___"),
            Err(ParseBytesError::InvalidNumber(_))
        ));
        assert!(matches!(
            parse_bytes("_ B"),
            Err(ParseBytesError::InvalidNumber(_))
        ));
    }

    #[test]
    fn carry_rounding_and_u64_max_format_cleanly_and_reparse() {
        assert_eq!(format_bytes_compact(ByteSize(999_949)), "999.9K");
        assert_eq!(format_bytes_compact(ByteSize(999_950)), "1.0M");
        assert_eq!(format_bytes_compact(ByteSize(999_999)), "1.0M");
        assert_eq!(format_bytes_compact(ByteSize(999_999_999)), "1.0G");
        assert_eq!(format_bytes_iec(ByteSize(1_048_575)), "1.0 MiB");
        assert_eq!(format_bytes_iec(ByteSize(1_023_999)), "1000.0 KiB");

        let max_si = format_bytes_compact(ByteSize(u64::MAX));
        let max_iec = format_bytes_iec(ByteSize(u64::MAX));
        assert_eq!(max_si, "18446744.0T");
        assert_eq!(max_iec, "16777215.9 TiB");
        assert!(parse_bytes(&max_si).is_ok());
        assert!(parse_bytes(&max_iec).is_ok());
    }

    #[test]
    fn formats_expected_iec_and_compact() {
        assert_eq!(format_bytes_iec(ByteSize(0)), "0 B");
        assert_eq!(format_bytes_iec(ByteSize(512)), "512 B");
        assert_eq!(format_bytes_iec(ByteSize(1536)), "1.5 KiB");
        assert_eq!(format_bytes_compact(ByteSize(512)), "512B");
        assert_eq!(format_bytes_compact(ByteSize(1500)), "1.5K");
        assert_eq!(format_bytes_compact(ByteSize(1536)), "1.5K");
        assert_eq!(format_bytes_compact(ByteSize(1_000_000_000)), "1.0G");
        assert_eq!(
            parse_bytes(&format_bytes_compact(ByteSize(1_000_000_000))).unwrap(),
            ByteSize(1_000_000_000)
        );
    }

    #[test]
    fn parses_more_than_12_fractional_digits_without_truncation() {
        // 0.0000000000009 TB = 0.9 B -> rounds to 1 B (truncating to 12 digits gave 0 B).
        assert_eq!(parse_bytes("0.0000000000009 TB").unwrap(), ByteSize(1));
        assert_eq!(
            parse_bytes("1.0000000000005 TB").unwrap(),
            ByteSize(1_000_000_000_001)
        );
        // Many trailing 9s below 0.5 must not spuriously round up to 1.
        assert_eq!(
            parse_bytes("0.49999999999999999999 B").unwrap(),
            ByteSize(0)
        );
        // Long trailing zeros remain exact.
        assert_eq!(
            parse_bytes("1.5000000000000000000000 KiB").unwrap(),
            ByteSize(1536)
        );
        // Overflow after fractional rounding is still reported honestly.
        assert!(matches!(
            parse_bytes("18446744073709551615.9 B"),
            Err(ParseBytesError::Overflow)
        ));
    }

    proptest! {
        #[test]
        fn rt28_parse_bytes_iec_and_si_properties(
            n in 0_u64..10_000_000_u64,
            unit_idx in 0_usize..4_usize
        ) {
            let iec = ["B", "KiB", "MiB", "GiB"][unit_idx];
            let si = ["B", "KB", "MB", "GB"][unit_idx];
            let iec_mult = 1024_u64.pow(unit_idx as u32);
            let si_mult = 1000_u64.pow(unit_idx as u32);

            let parsed_iec = parse_bytes(&format!("{n} {iec}")).unwrap();
            let parsed_si = parse_bytes(&format!("{n} {si}")).unwrap();
            prop_assert_eq!(parsed_iec.0, n * iec_mult);
            prop_assert_eq!(parsed_si.0, n * si_mult);
            if unit_idx > 0 && n > 0 {
                prop_assert!(parsed_iec > parsed_si);
            }
        }

        #[test]
        fn rt28_formatted_iec_roundtrips_within_unit_tolerance(bytes in 0_u64..(1024_u64 * 1024 * 1024 * 1024)) {
            let formatted = format_bytes_iec(ByteSize(bytes));
            let reparsed = parse_bytes(&formatted).unwrap();
            let tolerance = if bytes < 1024 {
                0
            } else if bytes < 1024 * 1024 {
                103
            } else if bytes < 1024 * 1024 * 1024 {
                105_000
            } else {
                108_000_000
            };
            prop_assert!(reparsed.0.abs_diff(bytes) <= tolerance);
        }

        #[test]
        fn rt28_formatted_compact_roundtrips_within_unit_tolerance(bytes in 0_u64..(1000_u64 * 1000 * 1000 * 1000 * 10)) {
            let formatted = format_bytes_compact(ByteSize(bytes));
            let reparsed = parse_bytes(&formatted).unwrap();
            let tolerance = if bytes < 1000 {
                0
            } else if bytes < 1_000_000 {
                51
            } else if bytes < 1_000_000_000 {
                50_001
            } else if bytes < 1_000_000_000_000 {
                50_000_001
            } else {
                50_000_000_001
            };
            prop_assert!(
                reparsed.0.abs_diff(bytes) <= tolerance,
                "bytes={bytes} formatted={formatted} reparsed={} diff={}",
                reparsed.0,
                reparsed.0.abs_diff(bytes)
            );
        }

        #[test]
        fn rt28_arbitrary_strings_never_panic(s in ".*") {
            let _ = parse_bytes(&s);
        }
    }
}
