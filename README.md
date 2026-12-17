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
pyraqon report traces.json --prices builtin
pyraqon report traces.json.gz --prices prices.csv --group-by app.feature
pyraqon serve --prices builtin
```

For a spreadsheet, write the summary as CSV. `--format csv` is the same as `--csv`; the columns stay in a fixed order and `cost_usd` always has six decimals.

```bash
pyraqon report traces.json --prices prices.csv --format csv > summary.csv
```

Both `application/x-protobuf` and `application/json` OTLP bodies (plain or `Content-Encoding: gzip`) decode identically on loopback `127.0.0.1:4318`. Pass `--prices builtin` to use the embedded verified frontier catalog (`prices.verified.csv`) without maintaining a manual CSV.

### 3. Export Prometheus Metrics

```bash
pyraqon report traces.json --prices prices.csv --prometheus
pyraqon serve --prices prices.csv   # then scrape GET http://127.0.0.1:4318/metrics
```

Output is Prometheus text format 0.0.4. Series are `pyraqon_calls_total`, `pyraqon_errors_total`, `pyraqon_tokens_total{type=...}`, `pyraqon_cost_usd`, `pyraqon_cache_hit_ratio`, `pyraqon_call_duration_seconds{quantile=...}` and `pyraqon_time_to_first_chunk_seconds{quantile=...}`, labeled by provider and model (plus `group` with `--group-by`). A model with no price gets no cost series. `pyraqon_cost_usd` covers everything received since start or the last `POST /reset`, so scrape it as a gauge.

### 4. Enforce CI Spend and Latency Gates

```bash
pyraqon report traces.json --prices prices.csv --max-cost-usd 2.50 --max-p95-ms 4000
```

| Exit Code | Meaning |
| --- | --- |
| 0 | Within cost and tail latency budgets |
| 1 | Usage or input parse error |
| 3 | Total spend exceeded `--max-cost-usd` |
| 4 | Worst model p95 exceeded `--max-p95-ms` |

### 5. Use as a GitHub Action in CI

```yaml
- uses: nahianakhtar/Pyraqon@main
  with:
    traces: traces.json.gz
    prices: builtin         # or path to your custom prices.csv
    max-cost-usd: "2.50"
    max-p95-ms: "4000"
    group-by: app.feature
```

The composite action installs `pyraqon`, appends the cost and tail-latency summary table to `$GITHUB_STEP_SUMMARY`, exposes the structured report path via `report-json`, and fails the workflow with exit code `3` or `4` when a pull request exceeds your cost or `p95` budget.

## Accepted Attribute Names

The current OpenTelemetry GenAI names are read first, then older and third party names, so mixed fleets report together:

| Value | Names read, in order |
| --- | --- |
| Cache read tokens | `gen_ai.usage.cache_read.input_tokens`, `gen_ai.usage.cache_read_input_tokens`, `gen_ai.usage.cache_read_tokens`, `llm.token_count.prompt_details.cache_read` |
| Cache write tokens | `gen_ai.usage.cache_write.input_tokens`, `gen_ai.usage.cache_creation.input_tokens`, `gen_ai.usage.cache_creation_input_tokens`, `llm.token_count.prompt_details.cache_write` |
| Input and output tokens | `gen_ai.usage.input_tokens` or `prompt_tokens` or `llm.token_count.prompt`; `gen_ai.usage.output_tokens` or `completion_tokens` or `llm.token_count.completion` |
| Model and provider | `gen_ai.response.model`, `gen_ai.request.model`, `llm.model_name`; `gen_ai.provider.name`, `gen_ai.system`, `llm.provider` |

Cache tokens are treated as a subset of input tokens, as the GenAI conventions say.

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
