use pyraqon::money::{format_usd, parse_usd_micros};
use pyraqon::prices::PriceTable;
use pyraqon::report::Report;
use pyraqon::serve::{self, State};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

const USAGE: &str = "pyraqon: cost, latency and cache profiler for OpenTelemetry GenAI traces

USAGE:
  pyraqon report <trace files...> [--prices prices.csv | builtin] [--json | --csv | --prometheus]
                 [--max-cost-usd 25.00] [--max-p95-ms 4000] [--group-by ATTRIBUTE]
  pyraqon serve  [--addr 127.0.0.1:4318] [--prices prices.csv | builtin] [--allow-remote]

Trace files may be OTLP JSON, JSON lines (Collector file exporter), or OTLP protobuf,
optionally gzip compressed (.gz). Pass --prices builtin to use the embedded verified
frontier model price catalog. Use - to read from standard input. --group-by splits every
row by a span attribute (for example app.feature or gen_ai.operation.name, or span.name);
calls without it go in (none). --format csv|json|prometheus|table selects the output format (default: table).

EXIT CODES:
  0 ok   1 usage or input error   3 cost budget exceeded   4 p95 latency budget exceeded";

struct Opts {
    cmd: String,
    files: Vec<String>,
    prices: Option<String>,
    json: bool,
    csv: bool,
    prometheus: bool,
    max_cost: Option<u64>,
    max_p95_ms: Option<u64>,
    addr: String,
    allow_remote: bool,
    group_by: Option<String>,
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
        prometheus: false,
        max_cost: None,
        max_p95_ms: None,
        addr: "127.0.0.1:4318".into(),
        allow_remote: false,
        group_by: None,
    };
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        let mut val = |name: &str| it.next().cloned().ok_or(format!("{name} needs a value"));
        match a.as_str() {
            "--prices" => o.prices = Some(val("--prices")?),
            "--json" => o.json = true,
            "--csv" => o.csv = true,
            "--prometheus" => o.prometheus = true,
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
            "--format" => match val("--format")?.as_str() {
                "csv" => o.csv = true,
                "json" => o.json = true,
                "prometheus" => o.prometheus = true,
                "table" => {}
                other => {
                    return Err(format!(
                        "unknown --format {other} (expected table, json, csv or prometheus)"
                    ))
                }
            },
            "-h" | "--help" => o.cmd = "help".into(),
            s if s.starts_with("--") => return Err(format!("unknown flag {s}")),
            s => o.files.push(s.to_string()),
        }
    }
    Ok(o)
}

fn load_prices(path: &Option<String>) -> Result<PriceTable, String> {
    match path.as_deref() {
        Some("builtin") => Ok(PriceTable::verified_builtin()),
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
                    pyraqon::calls_from_bytes_grouped(&read_input(f)?, o.group_by.as_deref())
                        .map_err(|e| format!("{f}: {e}"))?,
                );
            }
            let r = Report::build(&calls, &prices);
            if o.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&r.to_json()).unwrap_or_default()
                );
            } else if o.prometheus {
                print!("{}", r.to_prometheus());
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
            eprintln!(
                "pyraqon listening on http://{addr}  (POST /v1/traces, GET /report, GET /metrics)"
            );
            serve::run(addr, o.allow_remote, state)?;
            Ok(ExitCode::SUCCESS)
        }
        "help" | "" => {
            println!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        "version" => {
            println!("pyraqon {}", env!("CARGO_PKG_VERSION"));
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
