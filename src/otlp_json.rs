//! OTLP JSON decoding (ExportTraceServiceRequest), as written by OTLP/HTTP JSON
//! exporters and by the OpenTelemetry Collector file exporter (one request per line).

use crate::span::{AttrVal, RawSpan};
use serde_json::Value;

fn num_u64(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::String(s)) => s.parse().unwrap_or(0),
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
        _ => 0,
    }
}

fn any_value(v: &Value) -> AttrVal {
    if let Some(s) = v.get("stringValue").and_then(Value::as_str) {
        return AttrVal::Str(s.to_string());
    }
    if let Some(i) = v.get("intValue") {
        let parsed = match i {
            Value::String(s) => s.parse().ok(),
            Value::Number(n) => n.as_i64(),
            _ => None,
        };
        return parsed.map(AttrVal::Int).unwrap_or(AttrVal::Other);
    }
    if let Some(d) = v.get("doubleValue") {
        let parsed = match d {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.parse().ok(),
            _ => None,
        };
        return parsed.map(AttrVal::Double).unwrap_or(AttrVal::Other);
    }
    if let Some(b) = v.get("boolValue").and_then(Value::as_bool) {
        return AttrVal::Bool(b);
    }
    AttrVal::Other
}

fn error_status(span: &Value) -> bool {
    match span.get("status").and_then(|s| s.get("code")) {
        Some(Value::Number(n)) => n.as_u64() == Some(2),
        Some(Value::String(s)) => s == "STATUS_CODE_ERROR" || s == "2",
        _ => false,
    }
}

fn arr<'a>(v: &'a Value, keys: &[&str]) -> &'a [Value] {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(Value::as_array))
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// Collect spans from one ExportTraceServiceRequest value.
pub fn spans_from_request(req: &Value, out: &mut Vec<RawSpan>) {
    for rs in arr(req, &["resourceSpans", "resource_spans"]) {
        for ss in arr(
            rs,
            &["scopeSpans", "scope_spans", "instrumentationLibrarySpans"],
        ) {
            for span in arr(ss, &["spans"]) {
                let mut raw = RawSpan {
                    name: span
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    start_ns: num_u64(span.get("startTimeUnixNano")),
                    end_ns: num_u64(span.get("endTimeUnixNano")),
                    error: error_status(span),
                    ..RawSpan::default()
                };
                for kv in arr(span, &["attributes"]) {
                    if let (Some(k), Some(v)) =
                        (kv.get("key").and_then(Value::as_str), kv.get("value"))
                    {
                        raw.attrs.insert(k.to_string(), any_value(v));
                    }
                }
                out.push(raw);
            }
        }
    }
}

/// Parse a whole document, or fall back to one JSON document per line.
pub fn parse_text(text: &str) -> Result<Vec<RawSpan>, String> {
    let mut out = Vec::new();
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Array(items)) => items.iter().for_each(|v| spans_from_request(v, &mut out)),
        Ok(v) => spans_from_request(&v, &mut out),
        Err(_) => {
            for (i, line) in text.lines().enumerate() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let v: Value = serde_json::from_str(line)
                    .map_err(|e| format!("line {}: not OTLP JSON ({e})", i + 1))?;
                spans_from_request(&v, &mut out);
            }
        }
    }
    Ok(out)
}
