//! Stack-only fixed-decimal telemetry formatting without float conversion tables.

use std::fmt::{self, Write};

use crate::ByteUnit;

/// Formats telemetry with 0–2 decimal places, ties to even, and standard numeric padding.
pub struct Fixed(pub f64);

impl Fixed {
    pub fn new(value: impl Into<f64>) -> Self {
        Self(value.into())
    }
}

impl fmt::Display for Fixed {
    #[inline(never)]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_nan() {
            return f.pad_integral(true, "", "NaN");
        }
        let positive = !self.0.is_sign_negative();
        if self.0.is_infinite() {
            return f.pad_integral(positive, "", "inf");
        }

        let decimals = f.precision().unwrap_or(0).min(2);
        let bits = self.0.to_bits();
        let exponent = ((bits >> 52) & 0x7ff) as i32;
        let mantissa = bits & ((1_u64 << 52) - 1);
        let (mantissa, shift) = if exponent == 0 {
            (mantissa, -1074)
        } else {
            (mantissa | (1_u64 << 52), exponent - 1075)
        };
        let mut scaled = mantissa * [1, 10, 100][decimals];
        if shift < 0 {
            let right = (-shift) as u32;
            scaled = if right >= 64 {
                0
            } else {
                let whole = scaled >> right;
                let remainder = scaled & ((1_u64 << right) - 1);
                let half = 1_u64 << (right - 1);
                whole + u64::from(remainder > half || (remainder == half && whole & 1 != 0))
            };
        }

        let mut digits = [b'0'; 312];
        let mut start = digits.len();
        loop {
            start -= 1;
            digits[start] = b'0' + (scaled % 10) as u8;
            scaled /= 10;
            if scaled == 0 {
                break;
            }
        }
        // Large finite values need decimal doubling instead of a saturating integer cast.
        for _ in 0..shift.max(0) {
            let mut carry = 0;
            for digit in digits[start..].iter_mut().rev() {
                let value = (*digit - b'0') * 2 + carry;
                *digit = b'0' + value % 10;
                carry = value / 10;
            }
            if carry != 0 {
                start -= 1;
                digits[start] = b'0' + carry;
            }
        }
        start = start.min(digits.len() - decimals - 1);
        if decimals != 0 {
            let point = digits.len() - decimals;
            digits.copy_within(start..point, start - 1);
            start -= 1;
            digits[point - 1] = b'.';
        }
        let text = std::str::from_utf8(&digits[start..]).map_err(|_| fmt::Error)?;
        f.pad_integral(positive, "", text)
    }
}

/// Appends a human-readable byte size (`B` / `KB` / `MB` / `GB`) into `buf` without allocating.
#[inline(never)]
pub fn write_bytes_unit(buf: &mut String, bytes: u64, unit: ByteUnit) {
    let base = unit.base();
    let kb = base;
    let mb = kb * base;
    let gb = mb * base;
    let units = unit.size_units();
    let b = bytes as f64;
    if b >= gb {
        let _ = write!(buf, "{:.2} {}", Fixed::new(b / gb), units[3]);
    } else if b >= mb {
        let _ = write!(buf, "{:.0} {}", Fixed::new(b / mb), units[2]);
    } else if b >= kb {
        let _ = write!(buf, "{:.0} {}", Fixed::new(b / kb), units[1]);
    } else {
        let _ = write!(buf, "{bytes} {}", units[0]);
    }
}

/// Appends a process memory size (`MB`/`GB` scale) into `buf` without allocating.
#[inline(never)]
pub fn write_mem_unit(buf: &mut String, bytes: u64, unit: ByteUnit) {
    let base = unit.base();
    let units = unit.size_units();
    let mb = bytes as f64 / (base * base);
    if mb >= base {
        let _ = write!(buf, "{:.2} {}", Fixed::new(mb / base), units[3]);
    } else if mb >= 50.0 {
        let _ = write!(buf, "{mb:.0} {}", units[2], mb = Fixed::new(mb));
    } else {
        let _ = write!(buf, "{mb:.1} {}", units[2], mb = Fixed::new(mb));
    }
}

/// Appends a byte-rate (`B/s` / `KB/s` / `MB/s` / `GB/s`) into `buf` without allocating.
#[inline(never)]
pub fn write_rate_unit(buf: &mut String, bps: u64, unit: ByteUnit) {
    let base_f = unit.base();
    let base = base_f as u64;
    let units = unit.rate_units();
    if bps >= base * base * base {
        let _ = write!(
            buf,
            "{:.2} {}",
            Fixed::new(bps as f64 / (base_f * base_f * base_f)),
            units[3]
        );
    } else if bps >= base * base {
        let _ = write!(
            buf,
            "{:.2} {}",
            Fixed::new(bps as f64 / (base_f * base_f)),
            units[2]
        );
    } else if bps >= base {
        let _ = write!(buf, "{:.0} {}", Fixed::new(bps as f64 / base_f), units[1]);
    } else {
        let _ = write!(buf, "{bps} {}", units[0]);
    }
}

/// Formats a compact floating-pill network rate (`B`, `K`/`Ki`, `M`/`Mi`) directly into `f`.
#[inline(never)]
pub fn write_compact_rate(f: &mut fmt::Formatter<'_>, bps: u64, unit: ByteUnit) -> fmt::Result {
    let kb = unit.base();
    let mb = kb * kb;
    let (k, m) = if unit == ByteUnit::BinaryIec {
        ("Ki", "Mi")
    } else {
        ("K", "M")
    };
    let b = bps as f64;
    if b >= mb {
        write!(f, "{:.1}{m}", Fixed::new(b / mb))
    } else if b >= kb {
        write!(f, "{:.0}{k}", Fixed::new(b / kb))
    } else {
        write!(f, "{bps}B")
    }
}

/// Appends a legacy MiB size with 1 decimal (`"{:.1} MB"`) into `buf`.
#[inline(never)]
pub fn write_bytes_mb(buf: &mut String, bytes: u64) {
    let _ = write!(
        buf,
        "{:.1} MB",
        Fixed::new(bytes as f64 / (1024.0 * 1024.0))
    );
}

/// Appends a legacy MiB/s rate with 2 decimals (`"{:.2} MB/s"`) into `buf`.
#[inline(never)]
pub fn write_rate_mb_s(buf: &mut String, bps: u64) {
    let _ = write!(
        buf,
        "{:.2} MB/s",
        Fixed::new(bps as f64 / (1024.0 * 1024.0))
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_matches_float_rounding_and_padding() {
        for value in [
            0.0,
            -0.0,
            0.05,
            0.15,
            1.25,
            1.35,
            2.675,
            9.995,
            12.25,
            99.95,
            -2.675,
            u64::MAX as f64,
            f64::MIN_POSITIVE,
            f64::from_bits(1),
            f64::MAX,
            f64::MIN,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            for precision in 0..=2 {
                assert_eq!(
                    format!("{:.precision$}", Fixed(value)),
                    format!("{value:.precision$}")
                );
            }
        }
        for i in -10_000..=10_000 {
            let value = i as f64 / 1000.0;
            assert_eq!(format!("{:.2}", Fixed(value)), format!("{value:.2}"));
            assert_eq!(format!("{:>4.1}", Fixed(value)), format!("{value:>4.1}"));
            assert_eq!(format!("{:>2.0}", Fixed(value)), format!("{value:>2.0}"));
        }
    }

    #[test]
    fn fixed_matches_sampled_float_bits() {
        let mut bits = 1_u64;
        for _ in 0..10_000 {
            bits = bits.wrapping_mul(6364136223846793005).wrapping_add(1);
            let value = f64::from_bits(bits);
            for precision in 0..=2 {
                assert_eq!(
                    format!("{:.precision$}", Fixed(value)),
                    format!("{value:.precision$}")
                );
            }
        }
    }
}
