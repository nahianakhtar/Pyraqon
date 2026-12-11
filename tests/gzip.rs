use pyraqon::gzip::{crc32, decompress};
use pyraqon::prices::PriceTable;
use pyraqon::serve::{serve_listener, State};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::{Arc, Mutex};

const PLAIN: &[u8] = include_bytes!("fixtures/spans200.json");
const DYNAMIC: &[u8] = include_bytes!("fixtures/spans200.json.gz");
const STORED: &[u8] = include_bytes!("fixtures/spans200.stored.gz");
const LIMIT: usize = 8 * 1024 * 1024;

#[test]
fn crc32_matches_known_value() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
}

#[test]
fn dynamic_huffman_and_stored_blocks_round_trip() {
    assert!(
        DYNAMIC.len() < PLAIN.len() / 3,
        "fixture really is compressed"
    );
    assert_eq!(decompress(DYNAMIC, LIMIT).unwrap(), PLAIN);
    assert_eq!(decompress(STORED, LIMIT).unwrap(), PLAIN);
}

#[test]
fn concatenated_members_are_joined() {
    let mut two = DYNAMIC.to_vec();
    two.extend_from_slice(STORED);
    let out = decompress(&two, LIMIT).unwrap();
    assert_eq!(out.len(), PLAIN.len() * 2);
}

#[test]
fn corruption_and_truncation_error_without_panicking() {
    let mut bad = DYNAMIC.to_vec();
    let n = bad.len();
    bad[n - 8] ^= 0xff;
    assert!(decompress(&bad, LIMIT).unwrap_err().contains("checksum"));
    for cut in 0..DYNAMIC.len() {
        assert!(decompress(&DYNAMIC[..cut], LIMIT).is_err(), "cut at {cut}");
    }
    // Flip every byte in turn: any outcome except a panic is acceptable.
    for i in 0..DYNAMIC.len() {
        let mut b = DYNAMIC.to_vec();
        b[i] ^= 0x55;
        let _ = decompress(&b, LIMIT);
    }
    assert!(decompress(b"not gzip at all, just text", LIMIT).is_err());
}

#[test]
fn output_limit_stops_expansion() {
    let err = decompress(DYNAMIC, 1000).unwrap_err();
    assert!(err.contains("size limit"), "{err}");
    let err = decompress(STORED, 1000).unwrap_err();
    assert!(err.contains("size limit"), "{err}");
}

#[test]
fn gzip_trace_files_decode_like_plain_ones() {
    let a = pyraqon::calls_from_bytes(PLAIN).unwrap();
    let b = pyraqon::calls_from_bytes(DYNAMIC).unwrap();
    assert_eq!(a.len(), 200);
    assert_eq!(a, b);
}

#[test]
fn cli_reads_gz_file() {
    let bin = env!("CARGO_BIN_EXE_pyraqon");
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/spans200.json.gz"
    );
    let out = Command::new(bin)
        .args(["report", path, "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["total_calls"], 200);
}

fn post(addr: &str, encoding: &str, body: &[u8]) -> String {
    let mut req = format!(
        "POST /v1/traces HTTP/1.1\r\nContent-Type: application/json\r\nContent-Encoding: {encoding}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    req.extend_from_slice(body);
    let mut s = TcpStream::connect(addr).unwrap();
    s.write_all(&req).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    out
}

#[test]
fn receiver_accepts_gzip_bodies() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let state = Arc::new(State {
        calls: Mutex::new(vec![]),
        prices: PriceTable::default(),
    });
    let st = Arc::clone(&state);
    std::thread::spawn(move || serve_listener(listener, st));

    assert!(post(&addr, "gzip", DYNAMIC).starts_with("HTTP/1.1 200"));
    assert_eq!(state.calls.lock().unwrap().len(), 200);
    assert!(post(&addr, "gzip", &DYNAMIC[..DYNAMIC.len() / 2]).starts_with("HTTP/1.1 400"));
    assert!(post(&addr, "zstd", DYNAMIC).starts_with("HTTP/1.1 415"));
    assert_eq!(state.calls.lock().unwrap().len(), 200);
}

#[test]
fn fixed_huffman_block_with_back_references() {
    let gz = [
        0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0x02, 0xff, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0xc8,
        0x40, 0x27, 0x01, 0xe3, 0x51, 0x3d, 0x8d, 0x17, 0, 0, 0,
    ];
    assert_eq!(decompress(&gz, LIMIT).unwrap(), b"hello hello hello hello");
}
