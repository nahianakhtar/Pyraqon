//! llmprof: exact cost, latency and prompt cache profiling for OpenTelemetry GenAI traces.

pub mod money;
pub mod otlp_json;
pub mod otlp_proto;
pub mod prices;
pub mod report;
pub mod serve;
pub mod span;

use span::{calls_from_spans, LlmCall};

/// Read a trace file in any supported form: OTLP JSON, JSON lines, or protobuf.
pub fn calls_from_bytes(bytes: &[u8]) -> Result<Vec<LlmCall>, String> {
    let first = bytes.iter().find(|b| !b.is_ascii_whitespace()).copied();
    let spans = match (first, std::str::from_utf8(bytes)) {
        (Some(b'{') | Some(b'['), Ok(text)) => otlp_json::parse_text(text)?,
        _ => otlp_proto::parse(bytes)?,
    };
    Ok(calls_from_spans(&spans))
}
