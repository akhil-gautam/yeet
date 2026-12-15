//! Compression pipeline:
//!
//! 1. walk the inputs in parallel (jwalk) and stat everything in parallel
//! 2. plan blocks: big files are cut into block-sized chunks, small files are
//!    bundled (grouped by extension so similar data compresses together)
//! 3. every core reads, dedups, probes and compresses whole blocks
//! 4. one writer thread appends finished blocks in whatever order they arrive
//!    (bounded channel = bounded memory), then writes the index + footer

use crate::codec::{self, Policy};
use crate::format::{self, BlockMeta, Codec, Entry, Extent, Index, Kind, HEADER_LEN, MAGIC, MAX_BLOCK};
use crate::progress::{Phase, Progress};
use crate::util::{ctx, pool};
use rayon::prelude::*;
use std::collections::{hash_map, HashMap};
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use xxhash_rust::xxh3::{xxh3_128, xxh3_64};

pub struct CompressOptions {
    pub inputs: Vec<PathBuf>,
    pub output: PathBuf,
    /// zstd level for blocks that get zstd (1..=22).
    pub level: i32,
    /// LZ4 for every compressible block.
    pub fast: bool,
    /// Worker threads, 0 = all cores.
    pub threads: usize,
    /// Block size in bytes; None = pick from input size and core count.
    pub block_size: Option<usize>,
    /// Store identical content once.
    pub dedup: bool,
    /// Live progress + cancellation for UIs.
    pub progress: Option<Arc<Progress>>,
}

#[derive(Debug, Default)]
pub struct CompressStats {
    pub entries: usize,
    pub files: usize,
    pub input_bytes: u64,
    pub archive_bytes: u64,
    /// Block counts indexed by `Codec as usize`.
    pub blocks: [u64; 3],
    pub dedup_bytes: u64,
    pub block_size: usize,
    pub threads: usize,
    pub elapsed: Duration,
}

struct Source {
    disk: PathBuf,
    entry: Entry,
}

struct Piece {
    file: u32,
    offset: u64,
    len: u32,
}

struct Block {
    codec: Codec,
    data: Vec<u8>,
    raw_len: u32,
    checksum: u64,
}

struct Done {
    job: u64,
    block: Option<Block>,
    /// (file index, offset in file, where the bytes live)
    extents: Vec<(u32, u64, Extent)>,
    dedup_bytes: u64,
}

/// xxh3-128 of a piece -> where it's stored, plus where to re-read the original
/// so a hit is confirmed byte-for-byte (a fast hash, but exact dedup).
type DedupMap = Mutex<HashMap<u128, (Extent, u32, u64)>>;

pub fn run(o: &CompressOptions) -> io::Result<CompressStats> {
    let r = run_inner(o);
    if r.is_err() {
        let _ = fs::remove_file(&o.output);
    }
    r
}

fn run_inner(o: &CompressOptions) -> io::Result<CompressStats> {
    let start = Instant::now();
    let pool = pool(o.threads)?;
    let threads = pool.current_num_threads();
    let noop = Progress::new();
    let progress = o.progress.as_deref().unwrap_or(&noop);
    progress.set_phase(Phase::Scanning);

    let out = ctx(File::create(&o.output), o.output.display())?;
    let md = out.metadata()?;
    let skip = (md.dev(), md.ino()); // never archive the archive itself

    let mut sources = pool.install(|| collect(&o.inputs, skip, progress))?;
    sources.sort_unstable_by(|a, b| a.entry.path.cmp(&b.entry.path));
    sources.dedup_by(|a, b| a.entry.path == b.entry.path);
    if sources.len() > u32::MAX as usize {
        return Err(io::Error::other("too many files"));
    }

    let input_bytes: u64 = sources.iter().map(|s| file_size(s).unwrap_or(0)).sum();
    let bs = o.block_size.unwrap_or_else(|| auto_block_size(input_bytes, threads)).clamp(4096, MAX_BLOCK);
    let jobs = plan(&sources, bs);
    let n_files = sources.iter().filter(|s| file_size(s).is_some()).count() as u64;
    progress.set_totals(input_bytes, n_files);
    // Empty files have no data to process: count them as done up front.
    progress.add(0, sources.iter().filter(|s| file_size(s) == Some(0)).count() as u64);
    progress.set_phase(Phase::Working);
    let policy = Policy { level: o.level, fast: o.fast };
    let dedup: DedupMap = Mutex::new(HashMap::new());
    let dedup = o.dedup.then_some(&dedup);

    let n_sources = sources.len();
    let (tx, rx) = mpsc::sync_channel::<Done>(threads * 2);
    let (work, written) = std::thread::scope(|s| {
        let writer = s.spawn(move || write_blocks(rx, out, n_sources));
        let work = pool.install(|| {
            jobs.par_iter().enumerate().try_for_each(|(j, job)| {
                progress.check()?;
                let done = process(j as u64, job, &sources, &policy, dedup, progress)?;
                tx.send(done).map_err(|_| io::Error::other("archive writer stopped"))
            })
        });
        drop(tx);
        (work, writer.join().expect("writer thread panicked"))
    });
    // A writer error (e.g. disk full) is the root cause of any worker error.
    let mut wr = written?;
    work?;

    progress.check()?;
    progress.set_phase(Phase::Finishing);
    let mut files = 0;
    for (i, src) in sources.iter_mut().enumerate() {
        if let Kind::File { size, extents } = &mut src.entry.kind {
            files += 1;
            let mut v = std::mem::take(&mut wr.extents[i]);
            v.sort_unstable_by_key(|e| e.0);
            let covered: u64 = v.iter().map(|e| e.1.len as u64).sum();
            if covered != *size {
                return Err(io::Error::other(format!("internal error: incomplete data for {}", src.disk.display())));
            }
            *extents = v.into_iter().map(|e| e.1).collect();
        }
    }

    let entries = sources.len();
    let index = Index { entries: sources.into_iter().map(|s| s.entry).collect(), blocks: wr.blocks };
    let archive_bytes = wr.pos + format::write_trailer(&mut wr.w, wr.pos, &index)?;
    wr.w.flush()?;

    Ok(CompressStats {
        entries,
        files,
        input_bytes,
        archive_bytes,
        blocks: wr.codecs,
        dedup_bytes: wr.dedup_bytes,
        block_size: bs,
        threads,
        elapsed: start.elapsed(),
    })
}

fn file_size(s: &Source) -> Option<u64> {
    match s.entry.kind {
        Kind::File { size, .. } => Some(size),
        _ => None,
    }
}

/// Enough blocks to keep every core busy (~8 per thread), within 256 KiB..4 MiB.
fn auto_block_size(total: u64, threads: usize) -> usize {
    let target = total / (threads as u64 * 8).max(1);
    (target as usize).next_power_of_two().clamp(256 << 10, 4 << 20)
}

/// Absolute path without resolving the final component (so a symlink input stays a symlink).
fn absolutize(p: &Path) -> io::Result<PathBuf> {
    match p.file_name() {
        Some(name) => {
            let parent = match p.parent() {
                Some(x) if !x.as_os_str().is_empty() => x,
                _ => Path::new("."),
            };
            Ok(ctx(fs::canonicalize(parent), parent.display())?.join(name))
        }
        None => ctx(fs::canonicalize(p), p.display()),
    }
}

fn collect(inputs: &[PathBuf], skip: (u64, u64), progress: &Progress) -> io::Result<Vec<Source>> {
    let mut bases = Vec::new();
    let mut paths = Vec::new();
    for input in inputs {
        let abs = absolutize(input)?;
        let base = abs.parent().map(Path::to_path_buf).unwrap_or_else(|| abs.clone());
        let md = ctx(fs::symlink_metadata(&abs), abs.display())?;
        let b = bases.len();
        bases.push(base);
        if md.is_dir() {
            for e in jwalk::WalkDir::new(&abs).skip_hidden(false).follow_links(false) {
                let e = e.map_err(|e| io::Error::other(e.to_string()))?;
                paths.push((e.path(), b));
                if paths.len() % 4096 == 0 {
                    progress.check()?;
                }
            }
        } else {
            paths.push((abs, b));
        }
    }
    paths
        .par_iter()
        .filter_map(|(p, b)| source(p, &bases[*b], skip).transpose())
        .collect()
}

fn source(p: &Path, base: &Path, skip: (u64, u64)) -> io::Result<Option<Source>> {
    let md = ctx(fs::symlink_metadata(p), p.display())?;
    if (md.dev(), md.ino()) == skip {
        return Ok(None);
    }
    let rel = p.strip_prefix(base).unwrap_or(p);
    if rel.as_os_str().is_empty() {
        return Ok(None);
    }
    let ft = md.file_type();
    let kind = if ft.is_dir() {
        Kind::Dir
    } else if ft.is_file() {
        Kind::File { size: md.len(), extents: Vec::new() }
    } else if ft.is_symlink() {
        Kind::Symlink { target: ctx(fs::read_link(p), p.display())?.into_os_string().into_vec() }
    } else {
        eprintln!("yeet: skipping special file {}", p.display());
        return Ok(None);
    };
    Ok(Some(Source {
        disk: p.to_path_buf(),
        entry: Entry {
            path: rel.as_os_str().as_bytes().to_vec(),
            mode: md.mode() & 0o7777,
            mtime_s: md.mtime(),
            mtime_ns: md.mtime_nsec() as u32,
            kind,
        },
    }))
}

fn extension(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|&c| c == b'.' || c == b'/') {
        Some(i) if path[i] == b'.' => &path[i + 1..],
        _ => b"",
    }
}

fn plan(sources: &[Source], bs: usize) -> Vec<Vec<Piece>> {
    let mut jobs = Vec::new();
    let mut small = Vec::new();
    for (i, s) in sources.iter().enumerate() {
        let Some(size) = file_size(s) else { continue };
        if size == 0 {
            continue;
        }
        if size >= bs as u64 {
            let mut off = 0;
            while off < size {
                let len = (size - off).min(bs as u64);
                jobs.push(vec![Piece { file: i as u32, offset: off, len: len as u32 }]);
                off += len;
            }
        } else {
            small.push(i);
        }
    }
    // Group small files by extension (paths are already sorted) for better ratios.
    small.sort_by(|&a, &b| extension(&sources[a].entry.path).cmp(extension(&sources[b].entry.path)).then(a.cmp(&b)));
    let mut cur = Vec::new();
    let mut cur_len = 0usize;
    for i in small {
        let size = file_size(&sources[i]).unwrap() as usize;
        if cur_len + size > bs && !cur.is_empty() {
            jobs.push(std::mem::take(&mut cur));
            cur_len = 0;
        }
        cur.push(Piece { file: i as u32, offset: 0, len: size as u32 });
        cur_len += size;
    }
    if !cur.is_empty() {
        jobs.push(cur);
    }
    jobs
}

fn process(
    j: u64,
    job: &[Piece],
    sources: &[Source],
    policy: &Policy,
    dedup: Option<&DedupMap>,
    progress: &Progress,
) -> io::Result<Done> {
    let total: usize = job.iter().map(|p| p.len as usize).sum();
    let mut buf = Vec::with_capacity(total);
    let mut extents = Vec::with_capacity(job.len());
    let mut dedup_bytes = 0;
    for p in job {
        let src = &sources[p.file as usize];
        let start = buf.len();
        buf.resize(start + p.len as usize, 0);
        let f = ctx(File::open(&src.disk), src.disk.display())?;
        ctx(f.read_exact_at(&mut buf[start..], p.offset), format_args!("{} (changed while archiving?)", src.disk.display()))?;
        let mut ext = Extent { block: j, offset: start as u32, len: p.len };
        if let Some(map) = dedup {
            let key = xxh3_128(&buf[start..]);
            let hit = {
                let mut m = map.lock().unwrap();
                match m.entry(key) {
                    hash_map::Entry::Occupied(e) => Some(*e.get()),
                    hash_map::Entry::Vacant(v) => {
                        v.insert((ext, p.file, p.offset));
                        None
                    }
                }
            };
            if let Some((stored, file, offset)) = hit {
                if same_as(&sources[file as usize], offset, &buf[start..]) {
                    ext = stored;
                    buf.truncate(start);
                    dedup_bytes += p.len as u64;
                }
            }
        }
        extents.push((p.file, p.offset, ext));
        let file_done = Some(p.offset + p.len as u64) == file_size(src);
        progress.add(p.len as u64, file_done as u64);
    }
    let block = if buf.is_empty() {
        None
    } else {
        let raw_len = buf.len() as u32;
        let checksum = xxh3_64(&buf);
        let (codec, data) = codec::encode(buf, policy)?;
        Some(Block { codec, data, raw_len, checksum })
    };
    Ok(Done { job: j, block, extents, dedup_bytes })
}

/// Re-read the original copy of a dedup hit and compare (only runs on real duplicates).
fn same_as(src: &Source, offset: u64, data: &[u8]) -> bool {
    let mut other = vec![0u8; data.len()];
    File::open(&src.disk).and_then(|f| f.read_exact_at(&mut other, offset)).is_ok() && other == data
}

struct Written {
    w: BufWriter<File>,
    pos: u64,
    blocks: Vec<BlockMeta>,
    extents: Vec<Vec<(u64, Extent)>>,
    codecs: [u64; 3],
    dedup_bytes: u64,
}

fn write_blocks(rx: mpsc::Receiver<Done>, out: File, n_sources: usize) -> io::Result<Written> {
    let mut w = BufWriter::with_capacity(8 << 20, out);
    w.write_all(&MAGIC)?;
    let mut wr = Written {
        pos: HEADER_LEN,
        blocks: Vec::new(),
        extents: vec![Vec::new(); n_sources],
        codecs: [0; 3],
        dedup_bytes: 0,
        w,
    };
    for d in rx {
        if let Some(b) = d.block {
            wr.w.write_all(&b.data)?;
            wr.blocks.push(BlockMeta {
                id: d.job,
                offset: wr.pos,
                codec: b.codec,
                raw_len: b.raw_len,
                comp_len: b.data.len() as u32,
                checksum: b.checksum,
            });
            wr.pos += b.data.len() as u64;
            wr.codecs[b.codec as usize] += 1;
        }
        for (f, off, ext) in d.extents {
            wr.extents[f as usize].push((off, ext));
        }
        wr.dedup_bytes += d.dedup_bytes;
    }
    Ok(wr)
}
