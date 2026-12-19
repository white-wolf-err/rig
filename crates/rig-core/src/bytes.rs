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

        // Keep up to 12 fractional digits for exact u128 scaling without overflow.
        let frac_trimmed = &frac_str[..frac_str.len().min(12)];
        let scale = 10_u128.pow(frac_trimmed.len() as u32);
        let frac_val: u128 = if frac_trimmed.is_empty() {
            0
        } else {
            frac_trimmed
                .parse()
                .map_err(|_| ParseBytesError::InvalidNumber(num_part.to_owned()))?
        };

        let scaled = int_val
            .checked_mul(scale)
            .and_then(|v| v.checked_add(frac_val))
            .ok_or(ParseBytesError::Overflow)?;
        let total_num = scaled
            .checked_mul(mult)
            .and_then(|v| v.checked_add(scale / 2))
            .ok_or(ParseBytesError::Overflow)?;
        let bytes = total_num / scale;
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

/// Formats `bytes` using IEC units (`B`, `KiB`, `MiB`, `GiB`, `TiB`).
#[must_use]
pub fn format_bytes_iec(bytes: ByteSize) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    format_with_units(bytes.0, &UNITS, true)
}

/// Formats `bytes` in compact IEC notation (`512B`, `6.4M`, `1.9G`).
#[must_use]
pub fn format_bytes_compact(bytes: ByteSize) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    format_with_units(bytes.0, &UNITS, false)
}

fn format_with_units(bytes: u64, units: &[&str; 5], spaced: bool) -> String {
    if bytes < 1024 {
        return if spaced {
            format!("{bytes} {}", units[0])
        } else {
            format!("{bytes}{}", units[0])
        };
    }

    let mut value = bytes as f64;
    let mut idx = 0usize;
    while value >= 1024.0 && idx + 1 < units.len() {
        value /= 1024.0;
        idx += 1;
    }

    if spaced {
        format!("{value:.1} {}", units[idx])
    } else {
        format!("{value:.1}{}", units[idx])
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
    }

    #[test]
    fn formats_expected_iec_and_compact() {
        assert_eq!(format_bytes_iec(ByteSize(0)), "0 B");
        assert_eq!(format_bytes_iec(ByteSize(512)), "512 B");
        assert_eq!(format_bytes_iec(ByteSize(1536)), "1.5 KiB");
        assert_eq!(format_bytes_compact(ByteSize(1536)), "1.5K");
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
        fn rt28_arbitrary_strings_never_panic(s in ".*") {
            let _ = parse_bytes(&s);
        }
    }
}
