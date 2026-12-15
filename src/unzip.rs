//! Parallel `.zip` extraction.
//!
//! A zip compresses every entry independently and indexes them all in a
//! central directory at the end. So the directory is parsed once, and then
//! every core extracts whole entries at the same time, each with its own
//! positional (`pread`) cursor into the archive. Largest entries are started
//! first so one big file doesn't end up alone on one core at the end.
//!
//! Safety matches `.yeet` extraction: paths are confined to the destination,
//! files are opened with `O_NOFOLLOW`, symlinks are created last, every entry's
//! CRC-32 is verified, and an entry may not inflate past its declared size.

use crate::extract::{ExtractStats, TestStats, open_nofollow, safe_path};
use crate::progress::{Phase, Progress};
use crate::util::{bad, ctx, pool};
use rayon::prelude::*;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, File, FileTimes, Permissions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zip::ZipArchive;

const COPY_BUF: usize = 256 << 10;
const MAX_SYMLINK_TARGET: u64 = 4096;

/// True if the file starts with a zip signature (checked by content, not extension).
pub fn is_zip(path: &Path) -> bool {
    let mut sig = [0u8; 4];
    File::open(path).and_then(|f| f.read_exact_at(&mut sig, 0)).is_ok()
        && (sig == *b"PK\x03\x04" || sig == *b"PK\x05\x06" || sig == *b"PK\x07\x08")
}

/// A cloneable `Read + Seek` over a shared file: each clone has its own cursor
/// and its own read-ahead buffer. The zip reader asks for 8 KiB at a time; without
/// buffering that is millions of `pread` calls, which contend on the file in the
/// kernel when many threads read the same archive.
struct PRead {
    file: Arc<File>,
    len: u64,
    /// Logical position of the reader.
    pos: u64,
    buf: Vec<u8>,
    /// File offset of `buf[0]`; `buf` holds `buf_len` valid bytes.
    buf_at: u64,
    buf_len: usize,
}

const READ_AHEAD: usize = 1 << 20;

impl PRead {
    fn new(file: File) -> io::Result<Self> {
        let len = file.metadata()?.len();
        Ok(Self { file: Arc::new(file), len, pos: 0, buf: Vec::new(), buf_at: 0, buf_len: 0 })
    }
}

impl Clone for PRead {
    fn clone(&self) -> Self {
        // Each clone gets a fresh (lazily allocated) buffer.
        Self { file: self.file.clone(), len: self.len, pos: self.pos, buf: Vec::new(), buf_at: 0, buf_len: 0 }
    }
}

impl Read for PRead {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.pos >= self.len {
            return Ok(0);
        }
        // Large reads go straight to the file.
        if out.len() >= READ_AHEAD {
            let n = self.file.read_at(out, self.pos)?;
            self.pos += n as u64;
            return Ok(n);
        }
        let in_buf = self.pos >= self.buf_at && self.pos < self.buf_at + self.buf_len as u64;
        if !in_buf {
            if self.buf.len() != READ_AHEAD {
                self.buf = vec![0u8; READ_AHEAD];
            }
            self.buf_at = self.pos;
            self.buf_len = self.file.read_at(&mut self.buf, self.pos)?;
            if self.buf_len == 0 {
                return Ok(0);
            }
        }
        let off = (self.pos - self.buf_at) as usize;
        let n = out.len().min(self.buf_len - off);
        out[..n].copy_from_slice(&self.buf[off..off + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for PRead {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let new = match to {
            SeekFrom::Start(o) => o as i128,
            SeekFrom::End(o) => self.len as i128 + o as i128,
            SeekFrom::Current(o) => self.pos as i128 + o as i128,
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start of file"));
        }
        // The buffer stays valid; `read` checks whether the new position is inside it.
        self.pos = new as u64;
        Ok(self.pos)
    }
}

/// Run `work` over `order` on every thread of `pool`, each worker taking the next
/// index from a shared counter. With `order` sorted largest-first this is greedy
/// longest-job-first scheduling: the big entries start immediately on separate
/// cores. (Rayon's own splitting would leave the front of the list, the largest
/// entries, queued on a single thread while others steal the small ones.)
fn work_queue<S>(
    pool: &rayon::ThreadPool,
    order: &[usize],
    init: impl Fn() -> S + Sync,
    work: impl Fn(&mut S, usize) -> io::Result<()> + Sync,
) -> io::Result<()> {
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    pool.install(|| {
        (0..pool.current_num_threads()).into_par_iter().with_max_len(1).try_for_each(|_| {
            let mut state = init();
            loop {
                let k = next.fetch_add(1, Relaxed);
                if k >= order.len() || failed.load(Relaxed) {
                    return Ok(());
                }
                if let Err(e) = work(&mut state, order[k]) {
                    failed.store(true, Relaxed);
                    return Err(e);
                }
            }
        })
    })
}

fn zip_err(e: zip::result::ZipError) -> io::Error {
    match e {
        zip::result::ZipError::Io(e) => e,
        other => bad(format!("zip: {other}")),
    }
}

fn open(path: &Path) -> io::Result<ZipArchive<PRead>> {
    let file = ctx(File::open(path), path.display())?;
    ZipArchive::new(PRead::new(file)?).map_err(zip_err)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Dir,
    File,
    Symlink,
}

struct Item {
    index: usize,
    /// Relative path inside the archive (already validated).
    rel: PathBuf,
    kind: Kind,
    size: u64,
    mode: u32,
}

/// macOS adds AppleDouble metadata under `__MACOSX/`; it isn't real content.
fn is_mac_junk(rel: &Path) -> bool {
    matches!(rel.components().next(), Some(Component::Normal(c)) if c == "__MACOSX")
}

fn plan(za: &ZipArchive<PRead>) -> io::Result<Vec<Item>> {
    let mut items = Vec::with_capacity(za.len());
    for index in 0..za.len() {
        let e = za.by_index_data(index).map_err(zip_err)?;
        let raw = e.name().map_err(zip_err)?.into_owned();
        // `enclosed_name` rejects absolute paths and `..` escapes; `safe_path` re-checks.
        let rel = e.enclosed_name().ok_or_else(|| bad(format!("refusing unsafe path in zip: {raw}")))?;
        safe_path(Path::new("/"), rel.as_os_str().as_bytes())?;
        if is_mac_junk(&rel) {
            continue;
        }
        if e.encrypted() {
            return Err(bad(format!("{raw}: encrypted zip entries aren't supported")));
        }
        let kind = if e.is_dir() {
            Kind::Dir
        } else if e.is_symlink() {
            Kind::Symlink
        } else {
            Kind::File
        };
        let default_mode = if kind == Kind::Dir { 0o755 } else { 0o644 };
        let mode = e.unix_mode().map(|m| m & 0o7777).filter(|&m| m != 0).unwrap_or(default_mode);
        items.push(Item { index, rel, kind, size: e.size(), mode });
    }
    Ok(items)
}

/// Modification time: the UTC extended timestamp if present, else the DOS
/// timestamp (which zip stores in local time).
fn mtime_of<R: Read>(zf: &zip::read::ZipFile<'_, R>) -> Option<SystemTime> {
    for f in zf.extra_data_fields() {
        if let zip::ExtraField::ExtendedTimestamp(ts) = f {
            if let Some(secs) = ts.mod_time() {
                return Some(UNIX_EPOCH + Duration::from_secs(secs as u64));
            }
        }
    }
    let dt = zf.last_modified()?;
    // SAFETY: an all-zero `tm` is valid; mktime reads the fields we set and normalizes them.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = dt.year() as i32 - 1900;
    tm.tm_mon = dt.month() as i32 - 1;
    tm.tm_mday = dt.day() as i32;
    tm.tm_hour = dt.hour() as i32;
    tm.tm_min = dt.minute() as i32;
    tm.tm_sec = dt.second() as i32;
    tm.tm_isdst = -1;
    let t = unsafe { libc::mktime(&mut tm) };
    (t >= 0).then(|| UNIX_EPOCH + Duration::from_secs(t as u64))
}

fn finish(f: &File, mode: u32, mtime: Option<SystemTime>, p: &Path) -> io::Result<()> {
    ctx(f.set_permissions(Permissions::from_mode(mode)), p.display())?;
    if let Some(t) = mtime {
        ctx(f.set_times(FileTimes::new().set_modified(t)), p.display())?;
    }
    Ok(())
}

/// Stream one entry into `out` (or nowhere), enforcing its declared size. CRC is
/// verified by the zip reader when it hits the end of the entry.
fn copy_entry<R: Read>(
    zf: &mut zip::read::ZipFile<'_, R>,
    mut out: Option<&mut File>,
    buf: &mut [u8],
    declared: u64,
    progress: &Progress,
    what: &Path,
) -> io::Result<()> {
    let mut written = 0u64;
    loop {
        let n = ctx(zf.read(buf), what.display())?;
        if n == 0 {
            break;
        }
        written += n as u64;
        if written > declared {
            return Err(bad(format!("{}: larger than its declared size (corrupt or malicious zip)", what.display())));
        }
        if let Some(f) = out.as_deref_mut() {
            ctx(f.write_all(&buf[..n]), what.display())?;
        }
        progress.add(n as u64, 0);
    }
    if written != declared {
        return Err(bad(format!("{}: truncated entry", what.display())));
    }
    Ok(())
}

pub fn extract(archive: &Path, dest: &Path, threads: usize, progress: Option<&Progress>) -> io::Result<ExtractStats> {
    let start = Instant::now();
    let pool = pool(threads)?;
    let noop = Progress::new();
    let progress = progress.unwrap_or(&noop);
    progress.set_phase(Phase::Scanning);

    let za = open(archive)?;
    let items = plan(&za)?;
    let paths: Vec<PathBuf> = items.iter().map(|it| safe_path(dest, it.rel.as_os_str().as_bytes())).collect::<io::Result<_>>()?;

    let files: Vec<usize> = (0..items.len()).filter(|&i| items[i].kind == Kind::File).collect();
    let total: u64 = files.iter().map(|&i| items[i].size).sum();
    progress.set_totals(total, files.len() as u64);

    // Directories first (including parents of entries without a dir entry).
    ctx(fs::create_dir_all(dest), dest.display())?;
    let mut dirs: Vec<&Path> = items
        .iter()
        .zip(&paths)
        .map(|(it, p)| if it.kind == Kind::Dir { p.as_path() } else { p.parent().unwrap() })
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    dirs.sort_unstable();
    for d in dirs {
        ctx(fs::create_dir_all(d), d.display())?;
    }

    // Files: biggest first, all cores, one cloned archive handle + buffer per worker.
    progress.set_phase(Phase::Working);
    let mut order = files.clone();
    order.sort_unstable_by_key(|&i| std::cmp::Reverse(items[i].size));
    work_queue(
        &pool,
        &order,
        || (za.clone(), vec![0u8; COPY_BUF]),
        |(za, buf), i| {
            progress.check()?;
            let (it, p) = (&items[i], &paths[i]);
            let mut zf = za.by_index(it.index).map_err(zip_err)?;
            let mtime = mtime_of(&zf);
            let mut out = ctx(open_nofollow(p, true), p.display())?;
            copy_entry(&mut zf, Some(&mut out), buf, it.size, progress, &it.rel)?;
            finish(&out, it.mode, mtime, p)?;
            progress.add(0, 1);
            Ok(())
        },
    )?;

    // Symlinks after all regular files, so none can redirect a file write.
    progress.set_phase(Phase::Finishing);
    let mut za = za;
    for (it, p) in items.iter().zip(&paths).filter(|(it, _)| it.kind == Kind::Symlink) {
        if it.size > MAX_SYMLINK_TARGET {
            return Err(bad(format!("{}: symlink target too long", it.rel.display())));
        }
        let mut target = Vec::with_capacity(it.size as usize);
        let mut zf = za.by_index(it.index).map_err(zip_err)?;
        ctx((&mut zf).take(MAX_SYMLINK_TARGET).read_to_end(&mut target), it.rel.display())?;
        if let Ok(md) = fs::symlink_metadata(p) {
            if md.is_dir() {
                return Err(bad(format!("{}: a directory is in the way of a symlink", p.display())));
            }
            ctx(fs::remove_file(p), p.display())?;
        }
        ctx(symlink(OsStr::from_bytes(&target), p), p.display())?;
    }

    // Directory modes and times last, deepest first (writing into a dir bumps its mtime).
    let mut dir_items: Vec<usize> = (0..items.len()).filter(|&i| items[i].kind == Kind::Dir).collect();
    dir_items.sort_unstable_by_key(|&i| std::cmp::Reverse(paths[i].components().count()));
    for i in dir_items {
        let zf = za.by_index(items[i].index).map_err(zip_err)?;
        let mtime = mtime_of(&zf);
        drop(zf);
        let d = File::open(&paths[i])?;
        finish(&d, items[i].mode, mtime, &paths[i])?;
    }

    Ok(ExtractStats { entries: items.len(), bytes: total, elapsed: start.elapsed() })
}

/// Decompress every entry in parallel and verify its CRC, writing nothing.
pub fn test(archive: &Path, threads: usize) -> io::Result<TestStats> {
    let start = Instant::now();
    let pool = pool(threads)?;
    let za = open(archive)?;
    let items = plan(&za)?;
    let noop = Progress::new();
    let mut order: Vec<usize> = (0..items.len()).filter(|&i| items[i].kind != Kind::Dir).collect();
    order.sort_unstable_by_key(|&i| std::cmp::Reverse(items[i].size));
    work_queue(
        &pool,
        &order,
        || (za.clone(), vec![0u8; COPY_BUF]),
        |(za, buf), i| {
            let it = &items[i];
            let mut zf = za.by_index(it.index).map_err(zip_err)?;
            copy_entry(&mut zf, None, buf, it.size, &noop, &it.rel)
        },
    )?;
    Ok(TestStats {
        blocks: items.iter().filter(|it| it.kind != Kind::Dir).count(),
        bytes: items.iter().map(|it| it.size).sum(),
        elapsed: start.elapsed(),
    })
}

pub struct Listed {
    /// 'd', '-' or 'l'
    pub kind: char,
    pub mode: u32,
    pub size: u64,
    pub path: String,
}

pub fn list(archive: &Path) -> io::Result<(Vec<Listed>, u64)> {
    let za = open(archive)?;
    let items = plan(&za)?;
    let archive_bytes = fs::metadata(archive)?.len();
    let listed = items
        .into_iter()
        .map(|it| Listed {
            kind: match it.kind {
                Kind::Dir => 'd',
                Kind::File => '-',
                Kind::Symlink => 'l',
            },
            mode: it.mode,
            size: if it.kind == Kind::File { it.size } else { 0 },
            path: it.rel.to_string_lossy().into_owned(),
        })
        .collect();
    Ok((listed, archive_bytes))
}

/// The distinct first path components (used to pick a non-clobbering destination).
pub fn top_level(archive: &Path) -> io::Result<HashSet<PathBuf>> {
    let za = open(archive)?;
    Ok(plan(&za)?
        .into_iter()
        .filter_map(|it| match it.rel.components().next() {
            Some(Component::Normal(c)) => Some(PathBuf::from(c)),
            _ => None,
        })
        .collect())
}
