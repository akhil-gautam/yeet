//! On-disk format (all integers little-endian):
//!
//! ```text
//! header   "YEET" 0x01 0 0 0                      8 bytes
//! blocks   compressed block payloads, any order    (located via the index)
//! index    zstd-compressed Index (entries + block table)
//! footer   index_offset u64 | index_comp_len u64 | index_raw_len u64 | "TEEY\x01END"
//! ```
//!
//! Every block is independent, so blocks can be written and read by many
//! threads at once. A file's data is a list of extents (block, offset, len) in
//! file order; several files can share one block, and identical content is
//! stored once and referenced by every file that contains it.

use crate::util::bad;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Write};
use std::os::unix::fs::FileExt;

pub const MAGIC: [u8; 8] = *b"YEET\x01\0\0\0";
pub const FOOTER_MAGIC: [u8; 8] = *b"TEEY\x01END";
pub const HEADER_LEN: u64 = 8;
pub const FOOTER_LEN: u64 = 32;
pub const MAX_BLOCK: usize = 64 << 20;
const MAX_INDEX: u64 = 1 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Codec {
    Raw = 0,
    Lz4 = 1,
    Zstd = 2,
}

impl Codec {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Codec::Raw),
            1 => Some(Codec::Lz4),
            2 => Some(Codec::Zstd),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub block: u64,
    pub offset: u32,
    pub len: u32,
}

#[derive(Clone, Debug)]
pub enum Kind {
    Dir,
    File { size: u64, extents: Vec<Extent> },
    Symlink { target: Vec<u8> },
}

#[derive(Clone, Debug)]
pub struct Entry {
    /// Relative path, raw bytes, '/'-separated.
    pub path: Vec<u8>,
    pub mode: u32,
    pub mtime_s: i64,
    pub mtime_ns: u32,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug)]
pub struct BlockMeta {
    pub id: u64,
    pub offset: u64,
    pub codec: Codec,
    pub raw_len: u32,
    pub comp_len: u32,
    /// xxh3-64 of the uncompressed block.
    pub checksum: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Index {
    pub entries: Vec<Entry>,
    pub blocks: Vec<BlockMeta>,
}

struct Enc(Vec<u8>);

impl Enc {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, v: &[u8]) {
        self.u32(v.len() as u32);
        self.0.extend_from_slice(v);
    }
}

struct Dec<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Dec<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let end = self.p.checked_add(n).filter(|&e| e <= self.b.len());
        let end = end.ok_or_else(|| bad("corrupt index: truncated"))?;
        let s = &self.b[self.p..end];
        self.p = end;
        Ok(s)
    }
    fn arr<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        Ok(self.take(N)?.try_into().unwrap())
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.arr()?))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.arr()?))
    }
    fn i64(&mut self) -> io::Result<i64> {
        Ok(i64::from_le_bytes(self.arr()?))
    }
    fn bytes(&mut self) -> io::Result<Vec<u8>> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    /// Capacity hint that can't be abused to allocate more than the input.
    fn cap(&self, n: u64) -> usize {
        (n as usize).min(self.b.len() - self.p)
    }
}

impl Index {
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Enc(Vec::with_capacity(64 * self.entries.len() + 40 * self.blocks.len()));
        e.u64(self.entries.len() as u64);
        for en in &self.entries {
            let tag = match en.kind {
                Kind::Dir => 0,
                Kind::File { .. } => 1,
                Kind::Symlink { .. } => 2,
            };
            e.u8(tag);
            e.u32(en.mode);
            e.i64(en.mtime_s);
            e.u32(en.mtime_ns);
            e.bytes(&en.path);
            match &en.kind {
                Kind::Dir => {}
                Kind::File { size, extents } => {
                    e.u64(*size);
                    e.u32(extents.len() as u32);
                    for x in extents {
                        e.u64(x.block);
                        e.u32(x.offset);
                        e.u32(x.len);
                    }
                }
                Kind::Symlink { target } => e.bytes(target),
            }
        }
        e.u64(self.blocks.len() as u64);
        for b in &self.blocks {
            e.u64(b.id);
            e.u64(b.offset);
            e.u8(b.codec as u8);
            e.u32(b.raw_len);
            e.u32(b.comp_len);
            e.u64(b.checksum);
        }
        e.0
    }

    pub fn decode(b: &[u8]) -> io::Result<Index> {
        let mut d = Dec { b, p: 0 };
        let n = d.u64()?;
        let mut entries = Vec::with_capacity(d.cap(n));
        for _ in 0..n {
            let tag = d.u8()?;
            let mode = d.u32()?;
            let mtime_s = d.i64()?;
            let mtime_ns = d.u32()?;
            let path = d.bytes()?;
            let kind = match tag {
                0 => Kind::Dir,
                1 => {
                    let size = d.u64()?;
                    let n = d.u32()?;
                    let mut extents = Vec::with_capacity(d.cap(n as u64));
                    for _ in 0..n {
                        extents.push(Extent { block: d.u64()?, offset: d.u32()?, len: d.u32()? });
                    }
                    Kind::File { size, extents }
                }
                2 => Kind::Symlink { target: d.bytes()? },
                t => return Err(bad(format!("corrupt index: unknown entry kind {t}"))),
            };
            entries.push(Entry { path, mode, mtime_s, mtime_ns, kind });
        }
        let n = d.u64()?;
        let mut blocks = Vec::with_capacity(d.cap(n));
        for _ in 0..n {
            let id = d.u64()?;
            let offset = d.u64()?;
            let c = d.u8()?;
            let codec = Codec::from_u8(c).ok_or_else(|| bad(format!("corrupt index: unknown codec {c}")))?;
            blocks.push(BlockMeta { id, offset, codec, raw_len: d.u32()?, comp_len: d.u32()?, checksum: d.u64()? });
        }
        Ok(Index { entries, blocks })
    }

    /// Check every offset and length so extraction can trust the index.
    fn validate(&self, index_offset: u64) -> io::Result<()> {
        let mut raw_lens = HashMap::with_capacity(self.blocks.len());
        for b in &self.blocks {
            let end = b.offset.checked_add(b.comp_len as u64);
            if b.offset < HEADER_LEN || end.is_none_or(|e| e > index_offset) {
                return Err(bad(format!("corrupt index: block {} out of bounds", b.id)));
            }
            if b.raw_len as usize > MAX_BLOCK {
                return Err(bad(format!("corrupt index: block {} too large", b.id)));
            }
            if raw_lens.insert(b.id, b.raw_len).is_some() {
                return Err(bad(format!("corrupt index: duplicate block {}", b.id)));
            }
        }
        for en in &self.entries {
            if let Kind::File { size, extents } = &en.kind {
                let mut total: u64 = 0;
                for x in extents {
                    let raw = *raw_lens.get(&x.block).ok_or_else(|| bad("corrupt index: missing block"))?;
                    if x.offset as u64 + x.len as u64 > raw as u64 {
                        return Err(bad("corrupt index: extent out of bounds"));
                    }
                    total += x.len as u64;
                }
                if total != *size {
                    return Err(bad("corrupt index: file size does not match its data"));
                }
            }
        }
        Ok(())
    }
}

/// Write the compressed index and footer. Returns the number of bytes written.
pub fn write_trailer<W: Write>(w: &mut W, index_offset: u64, index: &Index) -> io::Result<u64> {
    let raw = index.encode();
    let comp = zstd::bulk::compress(&raw, 3)?;
    w.write_all(&comp)?;
    w.write_all(&index_offset.to_le_bytes())?;
    w.write_all(&(comp.len() as u64).to_le_bytes())?;
    w.write_all(&(raw.len() as u64).to_le_bytes())?;
    w.write_all(&FOOTER_MAGIC)?;
    Ok(comp.len() as u64 + FOOTER_LEN)
}

/// Read and validate an archive's index. Returns the index and its offset.
pub fn read_index(f: &File) -> io::Result<(Index, u64)> {
    let len = f.metadata()?.len();
    if len < HEADER_LEN + FOOTER_LEN {
        return Err(bad("not a yeet archive (too small)"));
    }
    let mut header = [0u8; 8];
    f.read_exact_at(&mut header, 0)?;
    if header[..4] != MAGIC[..4] {
        return Err(bad("not a yeet archive"));
    }
    if header[4] != MAGIC[4] {
        return Err(bad(format!("unsupported yeet format version {}", header[4])));
    }
    let mut footer = [0u8; FOOTER_LEN as usize];
    f.read_exact_at(&mut footer, len - FOOTER_LEN)?;
    if footer[24..] != FOOTER_MAGIC {
        return Err(bad("corrupt archive: bad footer (truncated download?)"));
    }
    let word = |i: usize| u64::from_le_bytes(footer[i * 8..i * 8 + 8].try_into().unwrap());
    let (idx_off, comp_len, raw_len) = (word(0), word(1), word(2));
    if idx_off < HEADER_LEN || idx_off.checked_add(comp_len) != Some(len - FOOTER_LEN) {
        return Err(bad("corrupt archive: bad footer offsets"));
    }
    if raw_len > MAX_INDEX {
        return Err(bad("corrupt archive: index too large"));
    }
    let mut comp = vec![0u8; comp_len as usize];
    f.read_exact_at(&mut comp, idx_off)?;
    let raw = zstd::bulk::decompress(&comp, raw_len as usize).map_err(|e| bad(format!("corrupt index: {e}")))?;
    if raw.len() as u64 != raw_len {
        return Err(bad("corrupt index: wrong size"));
    }
    let index = Index::decode(&raw)?;
    index.validate(idx_off)?;
    Ok((index, idx_off))
}
