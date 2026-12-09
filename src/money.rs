//! Exact money arithmetic.
//!
//! Prices are stored as integer micro dollars per one million tokens. Multiplying a
//! token count by that price yields picodollars (1e-12 USD) with no rounding at all,
//! so totals over millions of calls never drift.

/// Parse a decimal USD amount such as `3`, `0.25` or `15.000125` into micro dollars.
/// More than six fractional digits is rejected rather than silently rounded.
pub fn parse_usd_micros(s: &str) -> Result<u64, String> {
    let s = s.trim().trim_start_matches('$');
    if s.is_empty() {
        return Err("empty amount".into());
    }
    let (whole, frac) = match s.split_once('.') {
        Some((w, f)) => (w, f),
        None => (s, ""),
    };
    if frac.len() > 6 {
        return Err(format!("amount {s} has more than 6 decimal places"));
    }
    let digits_ok = |p: &str| p.chars().all(|c| c.is_ascii_digit());
    if !digits_ok(whole) || !digits_ok(frac) || (whole.is_empty() && frac.is_empty()) {
        return Err(format!("amount {s} is not a plain decimal number"));
    }
    let w: u64 = if whole.is_empty() {
        0
    } else {
        whole
            .parse()
            .map_err(|_| format!("amount {s} is too large"))?
    };
    let mut f: u64 = if frac.is_empty() {
        0
    } else {
        frac.parse().unwrap_or(0)
    };
    for _ in frac.len()..6 {
        f *= 10;
    }
    w.checked_mul(1_000_000)
        .and_then(|v| v.checked_add(f))
        .ok_or_else(|| format!("amount {s} is too large"))
}

/// Picodollars for `tokens` at `micros_per_mtok`.
pub fn cost_pico(tokens: u64, micros_per_mtok: u64) -> u128 {
    tokens as u128 * micros_per_mtok as u128
}

/// Convert picodollars to micro dollars, rounding half up.
pub fn pico_to_micros(pico: u128) -> u128 {
    (pico + 500_000) / 1_000_000
}

/// Render picodollars as a USD string with six decimals, e.g. `12.345678`.
pub fn format_usd(pico: u128) -> String {
    let m = pico_to_micros(pico);
    format!("{}.{:06}", m / 1_000_000, m % 1_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_exact_amounts() {
        assert_eq!(parse_usd_micros("3").unwrap(), 3_000_000);
        assert_eq!(parse_usd_micros("0.25").unwrap(), 250_000);
        assert_eq!(parse_usd_micros("$15.000125").unwrap(), 15_000_125);
        assert_eq!(parse_usd_micros(".5").unwrap(), 500_000);
        assert!(parse_usd_micros("1.0000001").is_err());
        assert!(parse_usd_micros("1e3").is_err());
        assert!(parse_usd_micros("").is_err());
        assert!(parse_usd_micros("-1").is_err());
    }

    #[test]
    fn cost_has_no_drift() {
        // One million calls of 1 token at $0.000001 per Mtok sums exactly.
        let mut total: u128 = 0;
        for _ in 0..1_000_000 {
            total += cost_pico(1, 1);
        }
        assert_eq!(total, 1_000_000);
        assert_eq!(format_usd(cost_pico(1_000_000, 3_000_000)), "3.000000");
        assert_eq!(format_usd(cost_pico(1234, 2_500_000)), "0.003085");
    }
}
