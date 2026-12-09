//! Aggregation per provider and model, with exact quantiles and exact cost.

use crate::money::{cost_pico, format_usd};
use crate::prices::PriceTable;
use crate::span::LlmCall;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Nearest rank quantile on a sorted slice. Returns 0 for an empty slice.
pub fn quantile(sorted: &[u64], q: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (q * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

#[derive(Debug, Default, Clone)]
pub struct Group {
    pub group: String,
    pub provider: String,
    pub model: String,
    pub calls: u64,
    pub errors: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub cost_pico: Option<u128>,
    durations: Vec<u64>,
    ttfc: Vec<u64>,
    decode_rates_milli: Vec<u64>,
}

impl Group {
    pub fn p(&self, q: f64) -> u64 {
        quantile(&self.durations, q)
    }
    pub fn ttfc_p(&self, q: f64) -> Option<u64> {
        (!self.ttfc.is_empty()).then(|| quantile(&self.ttfc, q))
    }
    /// Share of input tokens served from the prompt cache, in basis points.
    pub fn cache_hit_bp(&self) -> u64 {
        if self.input_tokens == 0 {
            0
        } else {
            (self.cache_read_tokens as u128 * 10_000 / self.input_tokens as u128) as u64
        }
    }
}

/// Exact cost of one call. Cache tokens are counted inside input tokens per the
/// OpenTelemetry GenAI conventions, so they are subtracted before the plain input rate.
pub fn call_cost(c: &LlmCall, prices: &PriceTable) -> Option<u128> {
    let p = prices.lookup(&c.model)?;
    let cached = c.cache_read_tokens.saturating_add(c.cache_write_tokens);
    let plain = c.input_tokens.saturating_sub(cached);
    Some(
        cost_pico(plain, p.input)
            + cost_pico(c.cache_read_tokens, p.cache_read)
            + cost_pico(c.cache_write_tokens, p.cache_write)
            + cost_pico(c.output_tokens, p.output),
    )
}

#[derive(Debug, Default)]
pub struct Report {
    pub groups: Vec<Group>,
    pub total_calls: u64,
    pub total_cost_pico: u128,
    pub unpriced_models: Vec<String>,
    /// True when calls carried a `--group-by` label; adds a group column to every output.
    pub grouped: bool,
}

impl Report {
    pub fn build(calls: &[LlmCall], prices: &PriceTable) -> Report {
        let mut map: BTreeMap<(String, String, String), Group> = BTreeMap::new();
        for c in calls {
            let g = map
                .entry((c.group.clone(), c.provider.clone(), c.model.clone()))
                .or_insert_with(|| Group {
                    group: c.group.clone(),
                    provider: c.provider.clone(),
                    model: c.model.clone(),
                    cost_pico: Some(0),
                    ..Group::default()
                });
            g.calls += 1;
            g.errors += u64::from(c.error);
            g.input_tokens += c.input_tokens;
            g.output_tokens += c.output_tokens;
            g.cache_read_tokens += c.cache_read_tokens;
            g.cache_write_tokens += c.cache_write_tokens;
            g.reasoning_tokens += c.reasoning_tokens;
            g.durations.push(c.duration_ns);
            if let Some(t) = c.ttfc_ns {
                g.ttfc.push(t);
                let decode_ns = c.duration_ns.saturating_sub(t);
                if decode_ns > 0 && c.output_tokens > 0 {
                    // Output tokens per second, times 1000, kept as an integer.
                    let rate = c.output_tokens as u128 * 1_000_000_000_000 / decode_ns as u128;
                    g.decode_rates_milli.push(rate as u64);
                }
            }
            g.cost_pico = match (g.cost_pico, call_cost(c, prices)) {
                (Some(a), Some(b)) => Some(a + b),
                _ => None,
            };
        }
        let mut r = Report {
            total_calls: calls.len() as u64,
            grouped: calls.iter().any(|c| !c.group.is_empty()),
            ..Report::default()
        };
        for (_, mut g) in map {
            g.durations.sort_unstable();
            g.ttfc.sort_unstable();
            g.decode_rates_milli.sort_unstable();
            match g.cost_pico {
                Some(c) => r.total_cost_pico += c,
                None => {
                    if !r.unpriced_models.contains(&g.model) {
                        r.unpriced_models.push(g.model.clone())
                    }
                }
            }
            r.groups.push(g);
        }
        r
    }

    pub fn max_p95_ns(&self) -> u64 {
        self.groups.iter().map(|g| g.p(0.95)).max().unwrap_or(0)
    }

    pub fn to_json(&self) -> Value {
        let ms = |ns: u64| (ns as f64 / 1e6 * 1000.0).round() / 1000.0;
        let groups: Vec<Value> = self
            .groups
            .iter()
            .map(|g| {
                let mut v = json!({
                    "provider": g.provider,
                    "model": g.model,
                    "calls": g.calls,
                    "errors": g.errors,
                    "tokens": {
                        "input": g.input_tokens,
                        "output": g.output_tokens,
                        "cache_read": g.cache_read_tokens,
                        "cache_write": g.cache_write_tokens,
                        "reasoning": g.reasoning_tokens,
                    },
                    "cache_hit_ratio": g.cache_hit_bp() as f64 / 10_000.0,
                    "cost_usd": g.cost_pico.map(format_usd),
                    "latency_ms": {"p50": ms(g.p(0.50)), "p95": ms(g.p(0.95)), "p99": ms(g.p(0.99))},
                    "ttfc_ms": g.ttfc_p(0.5).map(|_| json!({
                        "p50": ms(g.ttfc_p(0.50).unwrap_or(0)),
                        "p95": ms(g.ttfc_p(0.95).unwrap_or(0)),
                        "p99": ms(g.ttfc_p(0.99).unwrap_or(0)),
                    })),
                    "decode_tokens_per_s_p50": (!g.decode_rates_milli.is_empty())
                        .then(|| quantile(&g.decode_rates_milli, 0.5) as f64 / 1000.0),
                });
                if self.grouped {
                    v["group"] = json!(g.group);
                }
                v
            })
            .collect();
        json!({
            "total_calls": self.total_calls,
            "total_cost_usd": format_usd(self.total_cost_pico),
            "unpriced_models": self.unpriced_models,
            "groups": groups,
        })
    }

    pub fn to_csv(&self) -> String {
        let mut s = String::from(if self.grouped { "group," } else { "" });
        s.push_str(
            "provider,model,calls,errors,input,output,cache_read,cache_write,reasoning,cache_hit_ratio,cost_usd,p50_ms,p95_ms,p99_ms,ttfc_p95_ms\n",
        );
        let ms = |ns: u64| format!("{:.3}", ns as f64 / 1e6);
        for g in &self.groups {
            if self.grouped {
                s.push_str(&csv_field(&g.group));
                s.push(',');
            }
            s.push_str(&format!(
                "{},{},{},{},{},{},{},{},{},{:.4},{},{},{},{},{}\n",
                csv_field(&g.provider),
                csv_field(&g.model),
                g.calls,
                g.errors,
                g.input_tokens,
                g.output_tokens,
                g.cache_read_tokens,
                g.cache_write_tokens,
                g.reasoning_tokens,
                g.cache_hit_bp() as f64 / 10_000.0,
                g.cost_pico.map(format_usd).unwrap_or_default(),
                ms(g.p(0.50)),
                ms(g.p(0.95)),
                ms(g.p(0.99)),
                g.ttfc_p(0.95).map(ms).unwrap_or_default(),
            ));
        }
        s
    }

    /// Prometheus text exposition format (version 0.0.4). Counters are totals over the
    /// calls loaded so far; latency rows are exact nearest rank quantiles in seconds.
    /// Series for unpriced models are left out of the cost metric rather than shown as zero.
    pub fn to_prometheus(&self) -> String {
        let mut s = String::new();
        let labels = |g: &Group, extra: &str| {
            let mut l = String::new();
            if self.grouped {
                l.push_str(&format!("group=\"{}\",", prom_escape(&g.group)));
            }
            l.push_str(&format!(
                "provider=\"{}\",model=\"{}\"",
                prom_escape(&g.provider),
                prom_escape(&g.model)
            ));
            if !extra.is_empty() {
                l.push(',');
                l.push_str(extra);
            }
            l
        };
        let family = |s: &mut String, name: &str, kind: &str, help: &str| {
            s.push_str(&format!("# HELP {name} {help}\n# TYPE {name} {kind}\n"));
        };

        family(
            &mut s,
            "pyraqon_calls_total",
            "counter",
            "Model calls seen.",
        );
        for g in &self.groups {
            s.push_str(&format!(
                "pyraqon_calls_total{{{}}} {}\n",
                labels(g, ""),
                g.calls
            ));
        }
        family(
            &mut s,
            "pyraqon_errors_total",
            "counter",
            "Model calls whose span status was error.",
        );
        for g in &self.groups {
            s.push_str(&format!(
                "pyraqon_errors_total{{{}}} {}\n",
                labels(g, ""),
                g.errors
            ));
        }
        family(&mut s, "pyraqon_tokens_total", "counter", "Tokens by type.");
        for g in &self.groups {
            for (kind, n) in [
                ("input", g.input_tokens),
                ("output", g.output_tokens),
                ("cache_read", g.cache_read_tokens),
                ("cache_write", g.cache_write_tokens),
                ("reasoning", g.reasoning_tokens),
            ] {
                s.push_str(&format!(
                    "pyraqon_tokens_total{{{}}} {n}\n",
                    labels(g, &format!("type=\"{kind}\""))
                ));
            }
        }
        family(
            &mut s,
            "pyraqon_cost_usd_total",
            "counter",
            "Exact spend in US dollars, priced models only.",
        );
        for g in &self.groups {
            if let Some(c) = g.cost_pico {
                s.push_str(&format!(
                    "pyraqon_cost_usd_total{{{}}} {}\n",
                    labels(g, ""),
                    format_usd(c)
                ));
            }
        }
        family(
            &mut s,
            "pyraqon_cache_hit_ratio",
            "gauge",
            "Share of input tokens served from the prompt cache.",
        );
        for g in &self.groups {
            s.push_str(&format!(
                "pyraqon_cache_hit_ratio{{{}}} {:.4}\n",
                labels(g, ""),
                g.cache_hit_bp() as f64 / 10_000.0
            ));
        }
        family(
            &mut s,
            "pyraqon_latency_seconds",
            "gauge",
            "Call duration quantiles.",
        );
        for g in &self.groups {
            for (q, label) in [(0.50, "0.5"), (0.95, "0.95"), (0.99, "0.99")] {
                s.push_str(&format!(
                    "pyraqon_latency_seconds{{{}}} {}\n",
                    labels(g, &format!("quantile=\"{label}\"")),
                    secs(g.p(q))
                ));
            }
        }
        family(
            &mut s,
            "pyraqon_time_to_first_chunk_seconds",
            "gauge",
            "Time to first chunk quantiles, streaming calls only.",
        );
        for g in &self.groups {
            for (q, label) in [(0.50, "0.5"), (0.95, "0.95"), (0.99, "0.99")] {
                if let Some(ns) = g.ttfc_p(q) {
                    s.push_str(&format!(
                        "pyraqon_time_to_first_chunk_seconds{{{}}} {}\n",
                        labels(g, &format!("quantile=\"{label}\"")),
                        secs(ns)
                    ));
                }
            }
        }
        s
    }

    pub fn to_table(&self) -> String {
        let mut s = String::new();
        if self.grouped {
            s.push_str(&format!("{:<22} ", "group"));
        }
        s.push_str(&format!(
            "{:<28} {:>6} {:>12} {:>12} {:>7} {:>14} {:>9} {:>9} {:>9}\n",
            "model",
            "calls",
            "input",
            "output",
            "cache",
            "cost_usd",
            "p50_ms",
            "p95_ms",
            "ttfc_p95"
        ));
        let ms = |ns: u64| format!("{:.1}", ns as f64 / 1e6);
        for g in &self.groups {
            if self.grouped {
                s.push_str(&format!("{:<22} ", truncate(&g.group, 22)));
            }
            s.push_str(&format!(
                "{:<28} {:>6} {:>12} {:>12} {:>6.1}% {:>14} {:>9} {:>9} {:>9}\n",
                truncate(&g.model, 28),
                g.calls,
                g.input_tokens,
                g.output_tokens,
                g.cache_hit_bp() as f64 / 100.0,
                g.cost_pico
                    .map(format_usd)
                    .unwrap_or_else(|| "unpriced".into()),
                ms(g.p(0.50)),
                ms(g.p(0.95)),
                g.ttfc_p(0.95).map(ms).unwrap_or_else(|| "n/a".into()),
            ));
        }
        s.push_str(&format!(
            "\ntotal calls {}   total cost ${}\n",
            self.total_calls,
            format_usd(self.total_cost_pico)
        ));
        if !self.unpriced_models.is_empty() {
            s.push_str(&format!(
                "no price for: {} (their cost is left out of the total)\n",
                self.unpriced_models.join(", ")
            ));
        }
        s
    }
}

/// Nanoseconds as decimal seconds with nine places, using integer math only.
fn secs(ns: u64) -> String {
    format!("{}.{:09}", ns / 1_000_000_000, ns % 1_000_000_000)
}

/// Escape a Prometheus label value: backslash, double quote and newline.
fn prom_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n - 1).collect::<String>() + "~"
    }
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_and_label_escaping() {
        assert_eq!(secs(0), "0.000000000");
        assert_eq!(secs(2_500_000_000), "2.500000000");
        assert_eq!(secs(1), "0.000000001");
        assert_eq!(prom_escape("a\\b\"c\nd"), "a\\\\b\\\"c\\nd");
    }

    #[test]
    fn nearest_rank() {
        let v: Vec<u64> = (1..=100).collect();
        assert_eq!(quantile(&v, 0.5), 50);
        assert_eq!(quantile(&v, 0.95), 95);
        assert_eq!(quantile(&v, 0.99), 99);
        assert_eq!(quantile(&v, 1.0), 100);
        assert_eq!(quantile(&[7], 0.99), 7);
        assert_eq!(quantile(&[], 0.5), 0);
    }
}
