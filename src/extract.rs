//! Parallel extraction: every block is read, decompressed and checksummed on its
//! own core, then its bytes are written straight into the (pre-sized) target
//! files with positional writes.

use crate::codec;
use crate::format::{self, BlockMeta, Extent, Index, Kind};
use crate::progress::{Phase, Progress};
use crate::util::{bad, ctx, pool};
use rayon::prelude::*;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File, FileTimes, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, FileExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use xxhash_rust::xxh3::xxh3_64;

pub struct ExtractOptions {
    pub archive: PathBuf,
    pub dest: PathBuf,
    pub threads: usize,
    /// Live progress + cancellation for UIs.
    pub progress: Option<Arc<Progress>>,
}

#[derive(Debug, Default)]
pub struct ExtractStats {
    pub entries: usize,
    pub bytes: u64,
    pub elapsed: Duration,
}

#[derive(Debug, Default)]
pub struct TestStats {
    pub blocks: usize,
    pub bytes: u64,
    pub elapsed: Duration,
}

/// Turn an archive path into a path under `dest`, refusing anything that could escape it.
pub(crate) fn safe_path(dest: &Path, raw: &[u8]) -> io::Result<PathBuf> {
    let rel = Path::new(OsStr::from_bytes(raw));
    let mut out = dest.to_path_buf();
    let mut any = false;
    for c in rel.components() {
        match c {
            Component::Normal(x) => {
                out.push(x);
                any = true;
            }
            Component::CurDir => {}
            _ => return Err(bad(format!("refusing unsafe path in archive: {}", rel.display()))),
        }
    }
    if !any {
        return Err(bad("empty path in archive"));
    }
    Ok(out)
}

pub fn read_block(archive: &File, b: &BlockMeta) -> io::Result<Vec<u8>> {
    let mut comp = vec![0u8; b.comp_len as usize];
    archive.read_exact_at(&mut comp, b.offset)?;
    let raw = codec::decode(b.codec, comp, b.raw_len as usize)
        .map_err(|e| bad(format!("block {} is corrupt: {e}", b.id)))?;
    if xxh3_64(&raw) != b.checksum {
        return Err(bad(format!("block {} failed its checksum (archive corrupt)", b.id)));
    }
    Ok(raw)
}

fn mtime(e: &format::Entry) -> FileTimes {
    let ns = Duration::from_nanos(e.mtime_ns as u64);
    let t: SystemTime = if e.mtime_s >= 0 {
        UNIX_EPOCH + Duration::from_secs(e.mtime_s as u64) + ns
    } else {
        UNIX_EPOCH - Duration::from_secs(e.mtime_s.unsigned_abs()) + ns
    };
    FileTimes::new().set_modified(t)
}

/// Apply mode and mtime through an open handle (fchmod/futimens: no path lookups).
fn finish(f: &File, e: &format::Entry, p: &Path) -> io::Result<()> {
    ctx(f.set_permissions(Permissions::from_mode(e.mode)), p.display())?;
    ctx(f.set_times(mtime(e)), p.display())
}

pub(crate) fn open_nofollow(p: &Path, create: bool) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(create)
        .truncate(create)
        .custom_flags(libc::O_NOFOLLOW)
        .open(p)
}

/// Extract a `.yeet` archive, or a `.zip` (detected by content).
pub fn run(o: &ExtractOptions) -> io::Result<ExtractStats> {
    if crate::unzip::is_zip(&o.archive) {
        return crate::unzip::extract(&o.archive, &o.dest, o.threads, o.progress.as_deref());
    }
    let start = Instant::now();
    let pool = pool(o.threads)?;
    let noop = Progress::new();
    let progress = o.progress.as_deref().unwrap_or(&noop);
    progress.set_phase(Phase::Scanning);
    let archive = ctx(File::open(&o.archive), o.archive.display())?;
    let (index, _) = format::read_index(&archive)?;
    let paths: Vec<PathBuf> = index.entries.iter().map(|e| safe_path(&o.dest, &e.path)).collect::<io::Result<_>>()?;
    ctx(fs::create_dir_all(&o.dest), o.dest.display())?;
    pool.install(|| extract_all(&archive, &index, &paths, progress))?;
    Ok(ExtractStats {
        entries: index.entries.len(),
        bytes: index.entries.iter().map(|e| if let Kind::File { size, .. } = e.kind { size } else { 0 }).sum(),
        elapsed: start.elapsed(),
    })
}

fn extract_all(archive: &File, index: &Index, paths: &[PathBuf], progress: &Progress) -> io::Result<()> {
    let entries = &index.entries;
    let size_of = |e: &format::Entry| if let Kind::File { size, .. } = e.kind { Some(size) } else { None };
    progress.set_totals(
        entries.iter().filter_map(size_of).sum(),
        entries.iter().filter(|e| size_of(e).is_some()).count() as u64,
    );
    progress.add(0, entries.iter().filter(|e| size_of(e) == Some(0)).count() as u64);
    progress.set_phase(Phase::Working);

    // 1. Directories (including parents of files that have no dir entry).
    let mut dirs: HashSet<&Path> = HashSet::new();
    for (e, p) in entries.iter().zip(paths) {
        match e.kind {
            Kind::Dir => dirs.insert(p),
            _ => dirs.insert(p.parent().unwrap()),
        };
    }
    let mut dirs: Vec<&Path> = dirs.into_iter().collect();
    dirs.sort_unstable();
    for d in dirs {
        ctx(fs::create_dir_all(d), d.display())?;
    }

    // 2. Files that are empty or split across several blocks are created up front
    //    (multi-block files pre-sized so blocks can write into them in any order).
    //    Single-block files are handled entirely by their block's worker below.
    let multi = |e: &format::Entry| matches!(&e.kind, Kind::File { extents, .. } if extents.len() != 1);
    entries.par_iter().zip(paths).try_for_each(|(e, p)| -> io::Result<()> {
        if let Kind::File { size, .. } = e.kind {
            if multi(e) {
                let f = ctx(open_nofollow(p, true), p.display())?;
                if size > 0 {
                    ctx(f.set_len(size), p.display())?;
                } else {
                    finish(&f, e, p)?;
                }
            }
        }
        Ok(())
    })?;

    // 3. Decompress every block on its own core and scatter it into the files.
    let block_pos: HashMap<u64, usize> = index.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
    let mut work: Vec<Vec<(usize, u64, Extent)>> = vec![Vec::new(); index.blocks.len()];
    for (i, e) in entries.iter().enumerate() {
        if let Kind::File { extents, .. } = &e.kind {
            let mut off = 0;
            for x in extents {
                work[block_pos[&x.block]].push((i, off, *x));
                off += x.len as u64;
            }
        }
    }
    index.blocks.par_iter().zip(&work).try_for_each(|(b, w)| -> io::Result<()> {
        if w.is_empty() {
            return Ok(());
        }
        progress.check()?;
        let raw = read_block(archive, b)?;
        for &(i, off, x) in w {
            let (e, p) = (&entries[i], &paths[i]);
            progress.add(x.len as u64, (Some(off + x.len as u64) == size_of(e)) as u64);
            let data = &raw[x.offset as usize..][..x.len as usize];
            if multi(e) {
                let f = ctx(open_nofollow(p, false), p.display())?;
                ctx(f.write_all_at(data, off), p.display())?;
            } else {
                // One open does create + write + mode + mtime.
                let mut f = ctx(open_nofollow(p, true), p.display())?;
                ctx(f.write_all(data), p.display())?;
                finish(&f, e, p)?;
            }
        }
        Ok(())
    })?;

    progress.set_phase(Phase::Finishing);
    // 4. Metadata for multi-block files, and symlinks (after all data is written).
    entries.par_iter().zip(paths).try_for_each(|(e, p)| -> io::Result<()> {
        match &e.kind {
            Kind::File { size, .. } if multi(e) && *size > 0 => {
                finish(&ctx(open_nofollow(p, false), p.display())?, e, p)?;
            }
            Kind::Symlink { target } => {
                if let Ok(md) = fs::symlink_metadata(p) {
                    if md.is_dir() {
                        return Err(bad(format!("{}: a directory is in the way of a symlink", p.display())));
                    }
                    ctx(fs::remove_file(p), p.display())?;
                }
                ctx(symlink(OsStr::from_bytes(target), p), p.display())?;
                let _ = fs::set_times_nofollow(p, mtime(e));
            }
            _ => {}
        }
        Ok(())
    })?;

    // 5. Directory metadata last (deepest first), since writing into a dir changes its mtime.
    let mut dir_entries: Vec<usize> = (0..entries.len()).filter(|&i| matches!(entries[i].kind, Kind::Dir)).collect();
    dir_entries.sort_unstable_by_key(|&i| Reverse(paths[i].components().count()));
    for i in dir_entries {
        let (e, p) = (&entries[i], &paths[i]);
        ctx(fs::set_permissions(p, Permissions::from_mode(e.mode)), p.display())?;
        ctx(fs::set_times(p, mtime(e)), p.display())?;
    }
    Ok(())
}

/// Decompress and checksum every block without writing anything.
pub fn test(archive: &Path, threads: usize) -> io::Result<TestStats> {
    if crate::unzip::is_zip(archive) {
        return crate::unzip::test(archive, threads);
    }
    let start = Instant::now();
    let pool = pool(threads)?;
    let f = ctx(File::open(archive), archive.display())?;
    let (index, _) = format::read_index(&f)?;
    pool.install(|| index.blocks.par_iter().try_for_each(|b| read_block(&f, b).map(drop)))?;
    Ok(TestStats {
        blocks: index.blocks.len(),
        bytes: index.blocks.iter().map(|b| b.raw_len as u64).sum(),
        elapsed: start.elapsed(),
    })
}
