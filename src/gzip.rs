//! Minimal gzip reader (RFC 1952 container, RFC 1951 deflate) with no dependencies.
//!
//! The OpenTelemetry Collector `otlphttp` exporter compresses request bodies with gzip by
//! default, and trace files are often stored as `.json.gz`. Output is capped so a small
//! hostile body cannot expand without bound.

/// True when the bytes start with the gzip magic number.
pub fn is_gzip(b: &[u8]) -> bool {
    b.len() >= 2 && b[0] == 0x1f && b[1] == 0x8b
}

/// Decompress one or more concatenated gzip members. Fails if the output would exceed `limit` bytes.
pub fn decompress(input: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut pos = 0;
    loop {
        pos = member(input, pos, &mut out, limit)?;
        if pos >= input.len() {
            return Ok(out);
        }
        if !is_gzip(&input[pos..]) {
            return Err("gzip: trailing bytes after the last member".into());
        }
    }
}

fn member(b: &[u8], mut pos: usize, out: &mut Vec<u8>, limit: usize) -> Result<usize, String> {
    let bad = |m: &str| format!("gzip: {m}");
    if b.len() < pos + 18 || !is_gzip(&b[pos..]) {
        return Err(bad("not a gzip stream"));
    }
    if b[pos + 2] != 8 {
        return Err(bad("unknown compression method"));
    }
    let flags = b[pos + 3];
    pos += 10;
    if flags & 4 != 0 {
        let n = u16::from_le_bytes([
            *b.get(pos).ok_or(bad("truncated"))?,
            *b.get(pos + 1).ok_or(bad("truncated"))?,
        ]);
        pos += 2 + n as usize;
    }
    for bit in [8u8, 16] {
        if flags & bit != 0 {
            let end = b.get(pos..).and_then(|s| s.iter().position(|&c| c == 0));
            pos += end.ok_or(bad("truncated header"))? + 1;
        }
    }
    if flags & 2 != 0 {
        pos += 2;
    }
    if pos >= b.len() {
        return Err(bad("truncated"));
    }
    let start = out.len();
    let used = inflate(&b[pos..], out, start, limit)?;
    pos += used;
    let tail = b.get(pos..pos + 8).ok_or(bad("missing trailer"))?;
    let crc = u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]);
    let size = u32::from_le_bytes([tail[4], tail[5], tail[6], tail[7]]);
    let data = &out[start..];
    if crc32(data) != crc {
        return Err(bad("checksum mismatch"));
    }
    if data.len() as u32 != size {
        return Err(bad("length mismatch"));
    }
    Ok(pos + 8)
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, t) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *t = c;
    }
    !data.iter().fold(!0u32, |c, &b| {
        table[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8)
    })
}

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
    bit: u32,
    nbits: u32,
}

impl Bits<'_> {
    fn need(&mut self, n: u32) -> Result<(), String> {
        while self.nbits < n {
            let b = *self.d.get(self.pos).ok_or("gzip: truncated data")?;
            self.pos += 1;
            self.bit |= (b as u32) << self.nbits;
            self.nbits += 8;
        }
        Ok(())
    }
    fn get(&mut self, n: u32) -> Result<u32, String> {
        if n == 0 {
            return Ok(0);
        }
        self.need(n)?;
        let v = self.bit & ((1u32 << n) - 1);
        self.bit >>= n;
        self.nbits -= n;
        Ok(v)
    }
}

/// Canonical Huffman table: symbol counts per length and symbols sorted by code.
struct Huff {
    count: [u16; 16],
    symbol: Vec<u16>,
}

impl Huff {
    fn new(lengths: &[u8]) -> Result<Huff, String> {
        let mut count = [0u16; 16];
        for &l in lengths {
            count[l as usize] += 1;
        }
        count[0] = 0;
        let mut left = 1i32;
        for c in &count[1..] {
            left = (left << 1) - *c as i32;
            if left < 0 {
                return Err("gzip: over-subscribed code".into());
            }
        }
        let mut offs = [0u16; 16];
        for i in 1..15 {
            offs[i + 1] = offs[i] + count[i];
        }
        let mut symbol = vec![0u16; lengths.len()];
        for (s, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbol[offs[l as usize] as usize] = s as u16;
                offs[l as usize] += 1;
            }
        }
        Ok(Huff { count, symbol })
    }

    fn decode(&self, br: &mut Bits) -> Result<u16, String> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= br.get(1)? as i32;
            let c = self.count[len] as i32;
            if code - c < first {
                return Ok(self.symbol[(index + (code - first)) as usize]);
            }
            index += c;
            first = (first + c) << 1;
            code <<= 1;
        }
        Err("gzip: invalid code".into())
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// Inflate one deflate stream, appending to `out`. Returns the number of input bytes used.
fn inflate(d: &[u8], out: &mut Vec<u8>, start: usize, limit: usize) -> Result<usize, String> {
    let mut br = Bits {
        d,
        pos: 0,
        bit: 0,
        nbits: 0,
    };
    loop {
        let last = br.get(1)?;
        match br.get(2)? {
            0 => {
                br.bit = 0;
                br.nbits = 0;
                let h = d.get(br.pos..br.pos + 4).ok_or("gzip: truncated data")?;
                let len = u16::from_le_bytes([h[0], h[1]]);
                if len != !u16::from_le_bytes([h[2], h[3]]) {
                    return Err("gzip: bad stored block".into());
                }
                br.pos += 4;
                let s = d
                    .get(br.pos..br.pos + len as usize)
                    .ok_or("gzip: truncated data")?;
                if out.len() - start + s.len() > limit {
                    return Err("gzip: output exceeds size limit".into());
                }
                out.extend_from_slice(s);
                br.pos += len as usize;
            }
            1 => {
                let mut l = [8u8; 288];
                l[144..256].fill(9);
                l[256..280].fill(7);
                codes(
                    &mut br,
                    out,
                    start,
                    limit,
                    &Huff::new(&l)?,
                    &Huff::new(&[5u8; 30])?,
                )?;
            }
            2 => {
                let nlen = br.get(5)? as usize + 257;
                let ndist = br.get(5)? as usize + 1;
                let ncode = br.get(4)? as usize + 4;
                if nlen > 286 || ndist > 30 {
                    return Err("gzip: bad block header".into());
                }
                const ORDER: [usize; 19] = [
                    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                ];
                let mut cl = [0u8; 19];
                for &o in ORDER.iter().take(ncode) {
                    cl[o] = br.get(3)? as u8;
                }
                let clh = Huff::new(&cl)?;
                let mut lengths = vec![0u8; nlen + ndist];
                let mut i = 0;
                while i < nlen + ndist {
                    let sym = clh.decode(&mut br)?;
                    let (val, rep) = match sym {
                        0..=15 => (sym as u8, 1),
                        16 => {
                            if i == 0 {
                                return Err("gzip: bad repeat".into());
                            }
                            (lengths[i - 1], 3 + br.get(2)? as usize)
                        }
                        17 => (0, 3 + br.get(3)? as usize),
                        _ => (0, 11 + br.get(7)? as usize),
                    };
                    if i + rep > nlen + ndist {
                        return Err("gzip: bad code lengths".into());
                    }
                    lengths[i..i + rep].fill(val);
                    i += rep;
                }
                let lit = Huff::new(&lengths[..nlen])?;
                let dist = Huff::new(&lengths[nlen..])?;
                codes(&mut br, out, start, limit, &lit, &dist)?;
            }
            _ => return Err("gzip: bad block type".into()),
        }
        if last == 1 {
            return Ok(br.pos);
        }
    }
}

fn codes(
    br: &mut Bits,
    out: &mut Vec<u8>,
    start: usize,
    limit: usize,
    lit: &Huff,
    dist: &Huff,
) -> Result<(), String> {
    loop {
        let sym = lit.decode(br)? as usize;
        match sym {
            0..=255 => {
                if out.len() - start >= limit {
                    return Err("gzip: output exceeds size limit".into());
                }
                out.push(sym as u8)
            }
            256 => return Ok(()),
            257..=285 => {
                let i = sym - 257;
                let len = LEN_BASE[i] as usize + br.get(LEN_EXTRA[i] as u32)? as usize;
                let ds = dist.decode(br)? as usize;
                if ds >= 30 {
                    return Err("gzip: bad distance code".into());
                }
                let back = DIST_BASE[ds] as usize + br.get(DIST_EXTRA[ds] as u32)? as usize;
                if back > out.len() - start {
                    return Err("gzip: distance too far back".into());
                }
                if out.len() - start + len > limit {
                    return Err("gzip: output exceeds size limit".into());
                }
                for _ in 0..len {
                    out.push(out[out.len() - back]);
                }
            }
            _ => return Err("gzip: bad length code".into()),
        }
    }
}
