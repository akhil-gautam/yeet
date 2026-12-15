//! Per-block codec choice and (de)compression.
//!
//! Each block is probed with LZ4 on a few small samples (cheap: LZ4 runs at
//! GB/s). Data that barely shrinks is stored raw, data that shrinks a little
//! gets LZ4 (fast, and zstd wouldn't gain much), and everything else gets zstd.

use crate::format::Codec;
use crate::util::bad;
use std::cell::RefCell;
use std::io;

/// Stored raw if the LZ4 probe can't get below this ratio.
const RAW_ABOVE: f64 = 0.97;
/// Use LZ4 instead of zstd if the LZ4 probe can't get below this ratio.
const LZ4_ABOVE: f64 = 0.90;
const SAMPLE: usize = 16 << 10;

pub struct Policy {
    pub level: i32,
    /// LZ4 for every compressible block (never zstd).
    pub fast: bool,
}

thread_local! {
    static ZC: RefCell<Option<(i32, zstd::bulk::Compressor<'static>)>> = const { RefCell::new(None) };
    static ZD: RefCell<Option<zstd::bulk::Decompressor<'static>>> = const { RefCell::new(None) };
}

fn probe_ratio(data: &[u8]) -> f64 {
    if data.len() <= 3 * SAMPLE {
        return lz4_flex::block::compress(data).len() as f64 / data.len() as f64;
    }
    let mut out = 0;
    for i in 0..3 {
        let start = (data.len() - SAMPLE) * i / 2;
        out += lz4_flex::block::compress(&data[start..start + SAMPLE]).len();
    }
    out as f64 / (3 * SAMPLE) as f64
}

pub fn choose(data: &[u8], p: &Policy) -> Codec {
    if data.len() < 64 {
        return Codec::Raw;
    }
    let r = probe_ratio(data);
    if r >= RAW_ABOVE {
        Codec::Raw
    } else if p.fast || r >= LZ4_ABOVE {
        Codec::Lz4
    } else {
        Codec::Zstd
    }
}

fn zstd_compress(data: &[u8], level: i32) -> io::Result<Vec<u8>> {
    ZC.with(|c| {
        let mut c = c.borrow_mut();
        if c.as_ref().map(|(l, _)| *l) != Some(level) {
            *c = Some((level, zstd::bulk::Compressor::new(level)?));
        }
        c.as_mut().unwrap().1.compress(data)
    })
}

/// Compress a block, falling back to raw when compression doesn't help.
pub fn encode(buf: Vec<u8>, p: &Policy) -> io::Result<(Codec, Vec<u8>)> {
    let codec = choose(&buf, p);
    let out = match codec {
        Codec::Raw => return Ok((Codec::Raw, buf)),
        Codec::Lz4 => lz4_flex::block::compress(&buf),
        Codec::Zstd => zstd_compress(&buf, p.level)?,
    };
    if out.len() >= buf.len() { Ok((Codec::Raw, buf)) } else { Ok((codec, out)) }
}

pub fn decode(codec: Codec, comp: Vec<u8>, raw_len: usize) -> io::Result<Vec<u8>> {
    let out = match codec {
        Codec::Raw => comp,
        Codec::Lz4 => lz4_flex::block::decompress(&comp, raw_len).map_err(|e| bad(format!("lz4 block: {e}")))?,
        Codec::Zstd => ZD
            .with(|d| {
                let mut d = d.borrow_mut();
                if d.is_none() {
                    *d = Some(zstd::bulk::Decompressor::new()?);
                }
                d.as_mut().unwrap().decompress(&comp, raw_len)
            })
            .map_err(|e| bad(format!("zstd block: {e}")))?,
    };
    if out.len() != raw_len {
        return Err(bad("block decompressed to the wrong size"));
    }
    Ok(out)
}
