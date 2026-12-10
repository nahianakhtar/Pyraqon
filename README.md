# Pyraqon: Native Rust OpenTelemetry Cost and Tail Latency Profiler for LLM Workloads

Author: **NAHIAN AKHTAR** · Systems Design, Protocol, ML and Applied AI Engineer (New York, USA) · [subvenyx.com](https://subvenyx.com/)

`pyraqon` reads OpenTelemetry GenAI spans, prices every model call using exact integer picodollar arithmetic, and reports per model spend, p50, p95, and p99 latency, time to first chunk, decode speed, and prompt cache hit ratio. It enforces deterministic CI budget gates when a test run exceeds your cost ceiling or latency SLA.

## Why Pyraqon Exists

Provider billing portals report monthly aggregates without isolating which feature, test suite, or prompt revision moved token spend or tail latency. OpenTelemetry GenAI spans already carry token counts, cache reads, and time to first chunk on every model invocation. `pyraqon` compiles into a single static Rust binary with one crate dependency (`serde_json`) and zero network calls.

Currency values never touch IEEE 754 floats: prices are stored in integer micro dollars per million tokens and call totals accumulate in integer picodollars with zero rounding drift across millions of spans.

## Installation and Build

```bash
cargo install --git https://github.com/nahianakhtar/Pyraqon
```

## Usage

### 1. Define a Price Table

```csv
model,input,output,cache_read,cache_write
example-large-model,3.00,15.00,0.30,3.75
example-small-*,0.25,1.25,0.025,0.3125
```

### 2. Profile Trace Files or Live OTLP Streams

```bash
pyraqon report traces.json --prices prices.csv
pyraqon report traces.json --prices prices.csv --group-by app.feature
pyraqon serve --prices prices.csv
```

Both `application/x-protobuf` and `application/json` OTLP bodies decode identically on loopback `127.0.0.1:4318`.

### Input Tokens With or Without Cache Tokens

The OpenTelemetry GenAI conventions count cache reads and writes inside `gen_ai.usage.input_tokens`. Some instrumentations copy provider counters as they are, where input tokens exclude cache tokens. Read that way, a trace gives a wrong cost and a cache hit ratio above 100%. Tell `pyraqon` which one your traces use:

```bash
pyraqon report traces.json --prices prices.csv --cache-accounting auto
```

| Value | Meaning |
| --- | --- |
| `inclusive` | Default. Input tokens already include cache tokens. |
| `exclusive` | Input tokens exclude cache tokens, so they are added back. |
| `auto` | Per call, exclusive only when cache tokens exceed input tokens, which an inclusive call cannot do. |

`auto` cannot detect an exclusive trace where cache tokens happen to be smaller than input tokens. Use `exclusive` when you know your instrumentation. The flag applies to `report` only.

### 3. Enforce CI Spend and Latency Gates

```bash
pyraqon report traces.json --prices prices.csv --max-cost-usd 2.50 --max-p95-ms 4000
```

| Exit Code | Meaning |
| --- | --- |
| 0 | Within cost and tail latency budgets |
| 1 | Usage or input parse error |
| 3 | Total spend exceeded `--max-cost-usd` |
| 4 | Worst model p95 exceeded `--max-p95-ms` |

## Verification Suite

* JSON and protobuf decoding of identical spans produce bit identical internal call records.
* Verified across 100,000 synthetic calls with zero picodollar drift and exhaustive protobuf truncation fuzzing without panics.
* Live HTTP loopback tests exercise protobuf, JSON, grouping, and CLI budget exit codes.

```bash
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

Apache License, Version 2.0. Copyright (c) 2026 Nahian Akhtar, Subvenyx Systems International.
