//! Price table: a small CSV you keep next to your traces.
//!
//! ```text
//! model,input,output,cache_read,cache_write
//! my-large-model,3.00,15.00,0.30,3.75
//! my-small-*,0.25,1.25,0.03,0.30
//! ```
//!
//! Every value is USD per one million tokens. A trailing `*` matches by prefix, and the
//! longest matching prefix wins. The tool ships no built in prices on purpose: vendor list
//! prices change, and a stale number in a cost report is worse than a missing one.

use crate::money::parse_usd_micros;

/// Verified frontier LLM pricing snapshot embedded for `--prices builtin`.
pub const VERIFIED_PRICES_CSV: &str = include_str!("../prices.verified.csv");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Price {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

#[derive(Debug, Clone, Default)]
pub struct PriceTable {
    exact: Vec<(String, Price)>,
    prefix: Vec<(String, Price)>,
}

impl PriceTable {
    /// Parse the embedded `prices.verified.csv` snapshot.
    pub fn verified_builtin() -> Self {
        Self::parse(VERIFIED_PRICES_CSV).expect("embedded prices.verified.csv must parse")
    }

    pub fn parse(csv: &str) -> Result<Self, String> {
        let mut t = PriceTable::default();
        let mut header_seen = false;
        for (i, raw) in csv.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let cols: Vec<&str> = line.split(',').map(str::trim).collect();
            if !header_seen {
                header_seen = true;
                if cols
                    .first()
                    .map(|c| c.eq_ignore_ascii_case("model"))
                    .unwrap_or(false)
                {
                    continue;
                }
            }
            if cols.len() < 3 {
                return Err(format!("prices line {}: need model,input,output", i + 1));
            }
            let get = |idx: usize| -> Result<u64, String> {
                match cols.get(idx) {
                    Some(v) if !v.is_empty() => {
                        parse_usd_micros(v).map_err(|e| format!("prices line {}: {e}", i + 1))
                    }
                    _ => Ok(0),
                }
            };
            let input = get(1)?;
            let p = Price {
                input,
                output: get(2)?,
                // Missing cache prices fall back to the plain input price, which never undercounts.
                cache_read: if cols.get(3).is_some_and(|v| !v.is_empty()) {
                    get(3)?
                } else {
                    input
                },
                cache_write: if cols.get(4).is_some_and(|v| !v.is_empty()) {
                    get(4)?
                } else {
                    input
                },
            };
            let name = cols[0].to_string();
            match name.strip_suffix('*') {
                Some(pre) => t.prefix.push((pre.to_string(), p)),
                None => t.exact.push((name, p)),
            }
        }
        t.prefix.sort_by_key(|e| std::cmp::Reverse(e.0.len()));
        Ok(t)
    }

    pub fn is_empty(&self) -> bool {
        self.exact.is_empty() && self.prefix.is_empty()
    }

    pub fn lookup(&self, model: &str) -> Option<Price> {
        self.exact
            .iter()
            .find(|(m, _)| m == model)
            .or_else(|| {
                self.prefix
                    .iter()
                    .find(|(p, _)| model.starts_with(p.as_str()))
            })
            .map(|(_, p)| *p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_beats_prefix_and_longest_prefix_wins() {
        let t = PriceTable::parse(
            "model,input,output,cache_read,cache_write\nacme-*,1,2\nacme-pro-*,5,10,0.5,6\nacme-pro-2,7,14,,\n",
        )
        .unwrap();
        assert_eq!(t.lookup("acme-pro-2").unwrap().input, 7_000_000);
        assert_eq!(t.lookup("acme-pro-2").unwrap().cache_read, 7_000_000);
        assert_eq!(t.lookup("acme-pro-9").unwrap().cache_read, 500_000);
        assert_eq!(t.lookup("acme-lite").unwrap().output, 2_000_000);
        assert!(t.lookup("other").is_none());
    }

    #[test]
    fn rejects_bad_numbers() {
        assert!(PriceTable::parse("m,abc,1").is_err());
        assert!(PriceTable::parse("m,1").is_err());
    }

    #[test]
    fn verified_builtin_catalog_parses_and_matches_frontier_models() {
        let t = PriceTable::verified_builtin();
        assert!(!t.is_empty());
        assert_eq!(t.lookup("claude-sonnet-4.6").unwrap().input, 3_000_000);
        assert_eq!(
            t.lookup("anthropic/claude-sonnet-4.6").unwrap().cache_read,
            300_000
        );
        assert_eq!(t.lookup("gpt-4o").unwrap().output, 10_000_000);
        assert_eq!(t.lookup("gemini-2.5-pro-preview").unwrap().input, 1_250_000);
    }
}
