//! Minimal protobuf decoder for the subset of ExportTraceServiceRequest this tool reads.
//!
//! Field numbers follow opentelemetry/proto/trace/v1/trace.proto and common/v1/common.proto.
//! Unknown fields are skipped, so newer exporters keep working.

use crate::span::{AttrVal, RawSpan};

pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

type R<T> = Result<T, String>;

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0 }
    }
    fn done(&self) -> bool {
        self.pos >= self.buf.len()
    }
    fn varint(&mut self) -> R<u64> {
        let mut v: u64 = 0;
        for shift in (0..64).step_by(7) {
            let b = *self.buf.get(self.pos).ok_or("truncated varint")?;
            self.pos += 1;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err("varint too long".into())
    }
    fn fixed64(&mut self) -> R<u64> {
        let end = self.pos + 8;
        let b = self.buf.get(self.pos..end).ok_or("truncated fixed64")?;
        self.pos = end;
        Ok(u64::from_le_bytes(b.try_into().map_err(|_| "bad fixed64")?))
    }
    fn bytes(&mut self) -> R<&'a [u8]> {
        let len = self.varint()? as usize;
        let end = self.pos.checked_add(len).ok_or("length overflow")?;
        let b = self.buf.get(self.pos..end).ok_or("truncated field")?;
        self.pos = end;
        Ok(b)
    }
    fn key(&mut self) -> R<(u64, u8)> {
        let k = self.varint()?;
        Ok((k >> 3, (k & 7) as u8))
    }
    fn skip(&mut self, wire: u8) -> R<()> {
        match wire {
            0 => self.varint().map(|_| ()),
            1 => self.fixed64().map(|_| ()),
            2 => self.bytes().map(|_| ()),
            5 => {
                self.pos += 4;
                if self.pos > self.buf.len() {
                    return Err("truncated fixed32".into());
                }
                Ok(())
            }
            w => Err(format!("unsupported wire type {w}")),
        }
    }
}

fn utf8(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn any_value(buf: &[u8]) -> R<AttrVal> {
    let mut r = Reader::new(buf);
    let mut out = AttrVal::Other;
    while !r.done() {
        match r.key()? {
            (1, 2) => out = AttrVal::Str(utf8(r.bytes()?)),
            (2, 0) => out = AttrVal::Bool(r.varint()? != 0),
            (3, 0) => out = AttrVal::Int(r.varint()? as i64),
            (4, 1) => out = AttrVal::Double(f64::from_bits(r.fixed64()?)),
            (_, w) => r.skip(w)?,
        }
    }
    Ok(out)
}

fn key_value(buf: &[u8]) -> R<(String, AttrVal)> {
    let mut r = Reader::new(buf);
    let (mut k, mut v) = (String::new(), AttrVal::Other);
    while !r.done() {
        match r.key()? {
            (1, 2) => k = utf8(r.bytes()?),
            (2, 2) => v = any_value(r.bytes()?)?,
            (_, w) => r.skip(w)?,
        }
    }
    Ok((k, v))
}

fn status_is_error(buf: &[u8]) -> R<bool> {
    let mut r = Reader::new(buf);
    let mut err = false;
    while !r.done() {
        match r.key()? {
            (3, 0) => err = r.varint()? == 2,
            (_, w) => r.skip(w)?,
        }
    }
    Ok(err)
}

fn span(buf: &[u8]) -> R<RawSpan> {
    let mut r = Reader::new(buf);
    let mut s = RawSpan::default();
    while !r.done() {
        match r.key()? {
            (5, 2) => s.name = utf8(r.bytes()?),
            (7, 1) => s.start_ns = r.fixed64()?,
            (8, 1) => s.end_ns = r.fixed64()?,
            (9, 2) => {
                let (k, v) = key_value(r.bytes()?)?;
                s.attrs.insert(k, v);
            }
            (15, 2) => s.error = status_is_error(r.bytes()?)?,
            (_, w) => r.skip(w)?,
        }
    }
    Ok(s)
}

fn repeated(buf: &[u8], field: u64, mut each: impl FnMut(&[u8]) -> R<()>) -> R<()> {
    let mut r = Reader::new(buf);
    while !r.done() {
        match r.key()? {
            (f, 2) if f == field => each(r.bytes()?)?,
            (_, w) => r.skip(w)?,
        }
    }
    Ok(())
}

/// Decode an ExportTraceServiceRequest body.
pub fn parse(buf: &[u8]) -> R<Vec<RawSpan>> {
    let mut out = Vec::new();
    repeated(buf, 1, |rs| {
        repeated(rs, 2, |ss| {
            repeated(ss, 2, |sp| {
                out.push(span(sp)?);
                Ok(())
            })
        })
    })?;
    Ok(out)
}

/// Tiny encoder used by tests and the sample generator to build valid request bodies.
pub mod encode {
    pub fn varint(mut v: u64, out: &mut Vec<u8>) {
        while v >= 0x80 {
            out.push((v as u8) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
    pub fn field_bytes(field: u64, data: &[u8], out: &mut Vec<u8>) {
        varint(field << 3 | 2, out);
        varint(data.len() as u64, out);
        out.extend_from_slice(data);
    }
    pub fn field_fixed64(field: u64, v: u64, out: &mut Vec<u8>) {
        varint(field << 3 | 1, out);
        out.extend_from_slice(&v.to_le_bytes());
    }
    pub fn field_varint(field: u64, v: u64, out: &mut Vec<u8>) {
        varint(field << 3, out);
        varint(v, out);
    }
    pub fn kv_str(k: &str, v: &str) -> Vec<u8> {
        let mut any = Vec::new();
        field_bytes(1, v.as_bytes(), &mut any);
        let mut kv = Vec::new();
        field_bytes(1, k.as_bytes(), &mut kv);
        field_bytes(2, &any, &mut kv);
        kv
    }
    pub fn kv_int(k: &str, v: i64) -> Vec<u8> {
        let mut any = Vec::new();
        field_varint(3, v as u64, &mut any);
        let mut kv = Vec::new();
        field_bytes(1, k.as_bytes(), &mut kv);
        field_bytes(2, &any, &mut kv);
        kv
    }
    pub fn kv_double(k: &str, v: f64) -> Vec<u8> {
        let mut any = Vec::new();
        field_fixed64(4, v.to_bits(), &mut any);
        let mut kv = Vec::new();
        field_bytes(1, k.as_bytes(), &mut kv);
        field_bytes(2, &any, &mut kv);
        kv
    }
    /// Wrap encoded spans into ResourceSpans and ScopeSpans.
    pub fn request(spans: &[Vec<u8>]) -> Vec<u8> {
        let mut ss = Vec::new();
        for s in spans {
            field_bytes(2, s, &mut ss);
        }
        let mut rs = Vec::new();
        field_bytes(2, &ss, &mut rs);
        let mut req = Vec::new();
        field_bytes(1, &rs, &mut req);
        req
    }
    pub fn span(name: &str, start: u64, end: u64, attrs: &[Vec<u8>], error: bool) -> Vec<u8> {
        let mut s = Vec::new();
        field_bytes(5, name.as_bytes(), &mut s);
        field_fixed64(7, start, &mut s);
        field_fixed64(8, end, &mut s);
        for a in attrs {
            field_bytes(9, a, &mut s);
        }
        if error {
            let mut st = Vec::new();
            field_varint(3, 2, &mut st);
            field_bytes(15, &st, &mut s);
        }
        s
    }
}
