use llmprof::money::{format_usd, parse_usd_micros};
use llmprof::prices::PriceTable;
use llmprof::report::Report;
use llmprof::serve::{self, State};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

const USAGE: &str = "llmprof: cost, latency and cache profiler for OpenTelemetry GenAI traces

USAGE:
  llmprof report <trace files...> [--prices prices.csv] [--json | --csv]
                 [--max-cost-usd 25.00] [--max-p95-ms 4000] [--group-by ATTRIBUTE]
                 [--exclude-operation NAME[,NAME...]]
  llmprof serve  [--addr 127.0.0.1:4318] [--prices prices.csv] [--allow-remote]

Trace files may be OTLP JSON, JSON lines (Collector file exporter), or OTLP protobuf.
Use - to read from standard input. --group-by splits every row by a span attribute
(for example app.feature or gen_ai.operation.name, or span.name); calls without it go in (none).
--exclude-operation drops spans by gen_ai.operation.name (for example invoke_agent) so usage that
is rolled up onto agent spans is not counted twice.

EXIT CODES:
  0 ok   1 usage or input error   3 cost budget exceeded   4 p95 latency budget exceeded";

struct Opts {
    cmd: String,
    files: Vec<String>,
    prices: Option<String>,
    json: bool,
    csv: bool,
    max_cost: Option<u64>,
    max_p95_ms: Option<u64>,
    addr: String,
    allow_remote: bool,
    group_by: Option<String>,
    exclude_ops: Vec<String>,
}

fn parse_args(args: &[String]) -> Result<Opts, String> {
    let cmd = match args.first().map(String::as_str) {
        Some("-h") | Some("--help") | Some("help") => "help".to_string(),
        Some("-V") | Some("--version") => "version".to_string(),
        other => other.unwrap_or_default().to_string(),
    };
    let mut o = Opts {
        cmd,
        files: vec![],
        prices: None,
        json: false,
        csv: false,
        max_cost: None,
        max_p95_ms: None,
        addr: "127.0.0.1:4318".into(),
        allow_remote: false,
        group_by: None,
        exclude_ops: vec![],
    };
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        let mut val = |name: &str| it.next().cloned().ok_or(format!("{name} needs a value"));
        match a.as_str() {
            "--prices" => o.prices = Some(val("--prices")?),
            "--json" => o.json = true,
            "--csv" => o.csv = true,
            "--max-cost-usd" => o.max_cost = Some(parse_usd_micros(&val("--max-cost-usd")?)?),
            "--max-p95-ms" => {
                o.max_p95_ms = Some(
                    val("--max-p95-ms")?
                        .parse()
                        .map_err(|_| "--max-p95-ms takes an integer")?,
                )
            }
            "--addr" => o.addr = val("--addr")?,
            "--allow-remote" => o.allow_remote = true,
            "--group-by" => o.group_by = Some(val("--group-by")?),
            "--exclude-operation" => o.exclude_ops.extend(
                val("--exclude-operation")?
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
            ),
            "-h" | "--help" => o.cmd = "help".into(),
            s if s.starts_with("--") => return Err(format!("unknown flag {s}")),
            s => o.files.push(s.to_string()),
        }
    }
    Ok(o)
}

fn load_prices(path: &Option<String>) -> Result<PriceTable, String> {
    match path {
        Some(p) => {
            let text = std::fs::read_to_string(p).map_err(|e| format!("read {p}: {e}"))?;
            PriceTable::parse(&text)
        }
        None => Ok(PriceTable::default()),
    }
}

fn read_input(path: &str) -> Result<Vec<u8>, String> {
    if path == "-" {
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut std::io::stdin(), &mut buf).map_err(|e| e.to_string())?;
        Ok(buf)
    } else {
        std::fs::read(path).map_err(|e| format!("read {path}: {e}"))
    }
}

fn run() -> Result<ExitCode, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let o = parse_args(&args)?;
    match o.cmd.as_str() {
        "report" => {
            if o.files.is_empty() {
                return Err("report needs at least one trace file".into());
            }
            let prices = load_prices(&o.prices)?;
            let mut calls = Vec::new();
            for f in &o.files {
                calls.extend(
                    llmprof::calls_from_bytes_grouped(&read_input(f)?, o.group_by.as_deref())
                        .map_err(|e| format!("{f}: {e}"))?,
                );
            }
            let dropped = llmprof::span::exclude_operations(&mut calls, &o.exclude_ops);
            if dropped > 0 {
                eprintln!("excluded {dropped} spans by operation");
            } else if let Some(hint) = llmprof::span::double_count_hint(&calls) {
                eprintln!("{hint}");
            }
            let r = Report::build(&calls, &prices);
            if o.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&r.to_json()).unwrap_or_default()
                );
            } else if o.csv {
                print!("{}", r.to_csv());
            } else {
                print!("{}", r.to_table());
                if prices.is_empty() {
                    eprintln!("note: no --prices file given, so every cost shows as unpriced");
                }
            }
            if let Some(limit) = o.max_cost {
                let limit_pico = limit as u128 * 1_000_000;
                if r.total_cost_pico > limit_pico {
                    eprintln!(
                        "cost budget exceeded: ${} spent, limit ${}",
                        format_usd(r.total_cost_pico),
                        format_usd(limit_pico)
                    );
                    return Ok(ExitCode::from(3));
                }
            }
            if let Some(limit_ms) = o.max_p95_ms {
                let worst = r.max_p95_ns();
                if worst > limit_ms.saturating_mul(1_000_000) {
                    eprintln!(
                        "p95 latency budget exceeded: {:.1} ms, limit {limit_ms} ms",
                        worst as f64 / 1e6
                    );
                    return Ok(ExitCode::from(4));
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        "serve" => {
            let addr = o
                .addr
                .parse()
                .map_err(|_| format!("bad --addr {}", o.addr))?;
            let state = Arc::new(State {
                calls: Mutex::new(Vec::new()),
                prices: load_prices(&o.prices)?,
            });
            eprintln!("llmprof listening on http://{addr}  (POST /v1/traces, GET /report)");
            serve::run(addr, o.allow_remote, state)?;
            Ok(ExitCode::SUCCESS)
        }
        "help" | "" => {
            println!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        "version" => {
            println!("llmprof {}", env!("CARGO_PKG_VERSION"));
            Ok(ExitCode::SUCCESS)
        }
        other => Err(format!("unknown command {other}\n\n{USAGE}")),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}
