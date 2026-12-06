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

    /// Prometheus text exposition format (version 0.0.4). Cost is exact to six decimals.
    /// Groups without a price emit no cost sample, so a scrape never shows a made up zero.
    pub fn to_prometheus(&self) -> String {
        let mut s = String::new();
        let labels = |g: &Group, extra: &str| {
            let mut l = String::new();
            if self.grouped {
                l.push_str(&format!("group=\"{}\",", prom_escape(&g.group)));
            }
            l.push_str(&format!(
                "provider=\"{}\",model=\"{}\"{extra}",
                prom_escape(&g.provider),
                prom_escape(&g.model)
            ));
            l
        };
        let family = |s: &mut String, name: &str, kind: &str, help: &str, rows: Vec<String>| {
            if rows.is_empty() {
                return;
            }
            s.push_str(&format!("# HELP {name} {help}\n# TYPE {name} {kind}\n"));
            for r in rows {
                s.push_str(&format!("{name}{r}\n"));
            }
        };
        let rows = |f: &dyn Fn(&Group) -> Option<String>| -> Vec<String> {
            self.groups
                .iter()
                .filter_map(|g| f(g).map(|v| format!("{{{}}} {v}", labels(g, ""))))
                .collect()
        };
        family(
            &mut s,
            "llmprof_calls_total",
            "counter",
            "LLM calls seen.",
            rows(&|g| Some(g.calls.to_string())),
        );
        family(
            &mut s,
            "llmprof_errors_total",
            "counter",
            "LLM calls whose span status was ERROR.",
            rows(&|g| Some(g.errors.to_string())),
        );
        let mut tokens = Vec::new();
        for g in &self.groups {
            for (kind, n) in [
                ("input", g.input_tokens),
                ("output", g.output_tokens),
                ("cache_read", g.cache_read_tokens),
                ("cache_write", g.cache_write_tokens),
                ("reasoning", g.reasoning_tokens),
            ] {
                tokens.push(format!(
                    "{{{}}} {n}",
                    labels(g, &format!(",type=\"{kind}\""))
                ));
            }
        }
        family(
            &mut s,
            "llmprof_tokens_total",
            "counter",
            "Tokens by type. Cache tokens are included in input.",
            tokens,
        );
        family(
            &mut s,
            "llmprof_cost_usd_total",
            "counter",
            "Exact cost in US dollars from your price file.",
            rows(&|g| g.cost_pico.map(format_usd)),
        );
        family(
            &mut s,
            "llmprof_cache_hit_ratio",
            "gauge",
            "Share of input tokens served from the prompt cache.",
            rows(&|g| Some(format!("{:.4}", g.cache_hit_bp() as f64 / 10_000.0))),
        );
        let secs = |ns: u64| format!("{:.6}", ns as f64 / 1e9);
        let quantiles = |f: &dyn Fn(&Group, f64) -> Option<u64>| -> Vec<String> {
            let mut v = Vec::new();
            for g in &self.groups {
                for q in ["0.5", "0.95", "0.99"] {
                    let qf: f64 = q.parse().unwrap_or(0.5);
                    if let Some(ns) = f(g, qf) {
                        v.push(format!(
                            "{{{}}} {}",
                            labels(g, &format!(",quantile=\"{q}\"")),
                            secs(ns)
                        ));
                    }
                }
            }
            v
        };
        family(
            &mut s,
            "llmprof_latency_seconds",
            "gauge",
            "Span duration quantiles, nearest rank over all calls seen.",
            quantiles(&|g, q| Some(g.p(q))),
        );
        family(
            &mut s,
            "llmprof_ttfc_seconds",
            "gauge",
            "Time to first chunk quantiles, nearest rank.",
            quantiles(&|g, q| g.ttfc_p(q)),
        );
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

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n - 1).collect::<String>() + "~"
    }
}

fn prom_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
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
    fn nearest_rank() {
        let v: Vec<u64> = (1..=100).collect();
        assert_eq!(quantile(&v, 0.5), 50);
        assert_eq!(quantile(&v, 0.95), 95);
        assert_eq!(quantile(&v, 0.99), 99);
        assert_eq!(quantile(&v, 1.0), 100);
        assert_eq!(quantile(&[7], 0.99), 7);
        assert_eq!(quantile(&[], 0.5), 0);
    }

    #[test]
    fn prom_label_escaping() {
        assert_eq!(prom_escape("a\\b\"c\nd"), "a\\\\b\\\"c\\nd");
    }
}
