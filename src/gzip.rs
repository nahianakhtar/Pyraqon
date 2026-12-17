//! Minimal gzip reader (RFC 1952 container, RFC 1951 deflate) so compressed OTLP bodies
//! and `.gz` trace files can be read without a new dependency.
//!
//! Output size is capped by the caller, so a small hostile body cannot expand without limit.

/// True when the bytes start with the gzip magic number.
pub fn is_gzip(b: &[u8]) -> bool {
    b.len() >= 2 && b[0] == 0x1f && b[1] == 0x8b
}

/// Decompress one or more concatenated gzip members. Fails if the output would exceed `max_out`.
pub fn decompress(input: &[u8], max_out: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut pos = 0;
    loop {
        pos = member(input, pos, &mut out, max_out)?;
        if pos >= input.len() {
            return Ok(out);
        }
        if !is_gzip(&input[pos..]) {
            return Err("gzip: trailing bytes after last member".into());
        }
    }
}

fn member(b: &[u8], mut pos: usize, out: &mut Vec<u8>, max_out: usize) -> Result<usize, String> {
    if b.len() < pos + 18 || !is_gzip(&b[pos..]) {
        return Err("gzip: bad header".into());
    }
    if b[pos + 2] != 8 {
        return Err("gzip: unknown compression method".into());
    }
    let flg = b[pos + 3];
    pos += 10;
    if flg & 4 != 0 {
        let xlen = *b.get(pos).ok_or("gzip: truncated")? as usize
            | (*b.get(pos + 1).ok_or("gzip: truncated")? as usize) << 8;
        pos += 2 + xlen;
    }
    for bit in [8u8, 16] {
        if flg & bit != 0 {
            while *b.get(pos).ok_or("gzip: truncated")? != 0 {
                pos += 1;
            }
            pos += 1;
        }
    }
    if flg & 2 != 0 {
        pos += 2;
    }
    if pos > b.len() {
        return Err("gzip: truncated".into());
    }
    let start = out.len();
    let mut r = Bits { b, pos, bit: 0 };
    inflate(&mut r, out, max_out)?;
    let end = r.byte_pos();
    let trailer = b.get(end..end + 8).ok_or("gzip: missing trailer")?;
    let crc = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    let isize = u32::from_le_bytes([trailer[4], trailer[5], trailer[6], trailer[7]]);
    let data = &out[start..];
    if isize != data.len() as u32 {
        return Err("gzip: length check failed".into());
    }
    if crc != crc32(data) {
        return Err("gzip: crc check failed".into());
    }
    Ok(end + 8)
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
    let mut c = !0u32;
    for &x in data {
        c = table[((c ^ x as u32) & 0xff) as usize] ^ (c >> 8);
    }
    !c
}

struct Bits<'a> {
    b: &'a [u8],
    pos: usize,
    bit: u8,
}

impl Bits<'_> {
    fn one(&mut self) -> Result<u32, String> {
        let byte = *self.b.get(self.pos).ok_or("gzip: truncated stream")?;
        let v = (byte >> self.bit) & 1;
        self.bit += 1;
        if self.bit == 8 {
            self.bit = 0;
            self.pos += 1;
        }
        Ok(v as u32)
    }
    fn bits(&mut self, n: u32) -> Result<u32, String> {
        let mut v = 0;
        for i in 0..n {
            v |= self.one()? << i;
        }
        Ok(v)
    }
    fn align(&mut self) {
        if self.bit != 0 {
            self.bit = 0;
            self.pos += 1;
        }
    }
    fn byte_pos(&self) -> usize {
        self.pos + usize::from(self.bit != 0)
    }
}

/// Canonical Huffman table: code counts per length and symbols in code order.
struct Huffman {
    count: [u16; 16],
    symbol: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Huffman, String> {
        let mut count = [0u16; 16];
        for &l in lengths {
            count[l as usize] += 1;
        }
        count[0] = 0;
        let mut left: i32 = 1;
        for &c in &count[1..] {
            left = (left << 1) - c as i32;
            if left < 0 {
                return Err("gzip: over subscribed code".into());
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
        Ok(Huffman { count, symbol })
    }

    fn decode(&self, r: &mut Bits) -> Result<u16, String> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= r.one()? as i32;
            let count = self.count[len] as i32;
            if code - count < first {
                return Ok(self.symbol[(index + (code - first)) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("gzip: bad huffman code".into())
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

fn inflate(r: &mut Bits, out: &mut Vec<u8>, max_out: usize) -> Result<(), String> {
    let base = out.len();
    loop {
        let last = r.one()? == 1;
        match r.bits(2)? {
            0 => {
                r.align();
                let h = r.b.get(r.pos..r.pos + 4).ok_or("gzip: truncated stream")?;
                let len = u16::from_le_bytes([h[0], h[1]]);
                if len != !u16::from_le_bytes([h[2], h[3]]) {
                    return Err("gzip: bad stored block".into());
                }
                let len = len as usize;
                let data =
                    r.b.get(r.pos + 4..r.pos + 4 + len)
                        .ok_or("gzip: truncated stream")?;
                if out.len() + len > max_out {
                    return Err("gzip: expanded body too large".into());
                }
                out.extend_from_slice(data);
                r.pos += 4 + len;
            }
            1 => {
                let mut l = [8u8; 288];
                l[144..256].fill(9);
                l[256..280].fill(7);
                let lit = Huffman::new(&l)?;
                let dist = Huffman::new(&[5u8; 30])?;
                codes(r, out, base, max_out, &lit, &dist)?;
            }
            2 => {
                let nlen = r.bits(5)? as usize + 257;
                let ndist = r.bits(5)? as usize + 1;
                let ncode = r.bits(4)? as usize + 4;
                if nlen > 286 || ndist > 30 {
                    return Err("gzip: bad block header".into());
                }
                const ORDER: [usize; 19] = [
                    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                ];
                let mut cl = [0u8; 19];
                for &o in ORDER.iter().take(ncode) {
                    cl[o] = r.bits(3)? as u8;
                }
                let clh = Huffman::new(&cl)?;
                let mut lens = vec![0u8; nlen + ndist];
                let mut i = 0;
                while i < nlen + ndist {
                    let sym = clh.decode(r)?;
                    let (val, rep) = match sym {
                        0..=15 => (sym as u8, 1),
                        16 => {
                            if i == 0 {
                                return Err("gzip: bad repeat".into());
                            }
                            (lens[i - 1], 3 + r.bits(2)? as usize)
                        }
                        17 => (0, 3 + r.bits(3)? as usize),
                        _ => (0, 11 + r.bits(7)? as usize),
                    };
                    if i + rep > nlen + ndist {
                        return Err("gzip: bad code lengths".into());
                    }
                    lens[i..i + rep].fill(val);
                    i += rep;
                }
                let lit = Huffman::new(&lens[..nlen])?;
                let dist = Huffman::new(&lens[nlen..])?;
                codes(r, out, base, max_out, &lit, &dist)?;
            }
            _ => return Err("gzip: bad block type".into()),
        }
        if last {
            return Ok(());
        }
    }
}

fn codes(
    r: &mut Bits,
    out: &mut Vec<u8>,
    base: usize,
    max_out: usize,
    lit: &Huffman,
    dist: &Huffman,
) -> Result<(), String> {
    loop {
        let sym = lit.decode(r)? as usize;
        match sym {
            0..=255 => {
                if out.len() >= max_out {
                    return Err("gzip: expanded body too large".into());
                }
                out.push(sym as u8);
            }
            256 => return Ok(()),
            257..=285 => {
                let i = sym - 257;
                let len = LEN_BASE[i] as usize + r.bits(LEN_EXTRA[i] as u32)? as usize;
                let d = dist.decode(r)? as usize;
                if d >= 30 {
                    return Err("gzip: bad distance code".into());
                }
                let back = DIST_BASE[d] as usize + r.bits(DIST_EXTRA[d] as u32)? as usize;
                if back > out.len() - base {
                    return Err("gzip: distance too far back".into());
                }
                if out.len() + len > max_out {
                    return Err("gzip: expanded body too large".into());
                }
                for _ in 0..len {
                    out.push(out[out.len() - back]);
                }
            }
            _ => return Err("gzip: bad length code".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `printf 'hello hello hello hello\n' | gzip -9 -n`: a fixed Huffman block with a back reference.
    const HELLO: [u8; 29] = [
        31, 139, 8, 0, 0, 0, 0, 0, 2, 255, 203, 72, 205, 201, 201, 87, 200, 64, 39, 185, 0, 0, 136,
        89, 11, 24, 0, 0, 0,
    ];
    const DYNAMIC: &[u8] = include_bytes!("../tests/fixtures/dynamic.txt");
    const DYNAMIC_GZ: &[u8] = include_bytes!("../tests/fixtures/dynamic.txt.gz");
    const STORED_GZ: &[u8] = include_bytes!("../tests/fixtures/stored.txt.gz");

    #[test]
    fn fixed_huffman_block() {
        assert_eq!(
            decompress(&HELLO, 1024).unwrap(),
            b"hello hello hello hello\n"
        );
    }

    #[test]
    fn dynamic_huffman_block() {
        assert_eq!(decompress(DYNAMIC_GZ, 1 << 20).unwrap(), DYNAMIC);
    }

    #[test]
    fn stored_block() {
        assert_eq!(
            decompress(STORED_GZ, 1024).unwrap(),
            "stored block data".repeat(10).into_bytes()
        );
    }

    #[test]
    fn concatenated_members_join() {
        let mut two = HELLO.to_vec();
        two.extend_from_slice(&HELLO);
        assert_eq!(decompress(&two, 1024).unwrap().len(), 48);
    }

    #[test]
    fn corrupted_checksum_is_rejected() {
        let mut bad = HELLO.to_vec();
        bad[22] ^= 0xff;
        assert!(decompress(&bad, 1024).is_err());
    }

    #[test]
    fn crc32_known_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn rejects_garbage_and_truncation() {
        assert!(decompress(b"not gzip at all, really", 1024).is_err());
        assert!(decompress(&HELLO[..20], 1024).is_err());
        assert!(!is_gzip(b"{"));
        assert!(is_gzip(&HELLO));
    }

    #[test]
    fn output_cap_is_enforced() {
        assert!(decompress(&HELLO, 10).is_err());
        assert!(decompress(DYNAMIC_GZ, DYNAMIC.len() - 1).is_err());
        assert!(decompress(DYNAMIC_GZ, DYNAMIC.len()).is_ok());
    }
}
