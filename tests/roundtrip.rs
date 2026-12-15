use std::fs::{self, Permissions};
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use yeet::compress::{self, CompressOptions};
use yeet::extract::{self, ExtractOptions};
use yeet::format::{self, Entry, Index, Kind, HEADER_LEN, MAGIC};

fn noise(n: usize, mut seed: u64) -> Vec<u8> {
    (0..n)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        })
        .collect()
}

fn build_tree(root: &Path) {
    fs::create_dir_all(root.join("src/nested/deep")).unwrap();
    fs::create_dir_all(root.join("empty_dir")).unwrap();
    fs::write(root.join("empty.txt"), b"").unwrap();
    for i in 0..300 {
        fs::write(root.join(format!("src/file{i}.txt")), format!("hello number {i}\n").repeat(i + 1)).unwrap();
    }
    let dup = noise(100_000, 7);
    fs::write(root.join("src/nested/deep/dup1.bin"), &dup).unwrap();
    fs::write(root.join("src/nested/dup2.bin"), &dup).unwrap();
    fs::write(root.join("random.bin"), noise(3_000_000, 42)).unwrap();
    fs::write(root.join("text.log"), "a line of very compressible log text\n".repeat(150_000)).unwrap();
    symlink("src/file1.txt", root.join("link")).unwrap();
    symlink("does/not/exist", root.join("dangling")).unwrap();
    fs::set_permissions(root.join("src/file3.txt"), Permissions::from_mode(0o750)).unwrap();
    fs::set_permissions(root.join("src/nested"), Permissions::from_mode(0o700)).unwrap();
}

fn walk(root: &Path, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(root).unwrap() {
        let p = e.unwrap().path();
        out.push(p.clone());
        if fs::symlink_metadata(&p).unwrap().is_dir() {
            walk(&p, out);
        }
    }
}

fn assert_same(a: &Path, b: &Path) {
    let (mut pa, mut pb) = (Vec::new(), Vec::new());
    walk(a, &mut pa);
    walk(b, &mut pb);
    assert_eq!(pa.len(), pb.len(), "entry count differs");
    for p in pa {
        let q = b.join(p.strip_prefix(a).unwrap());
        let (ma, mb) = (fs::symlink_metadata(&p).unwrap(), fs::symlink_metadata(&q).unwrap());
        assert_eq!(ma.file_type(), mb.file_type(), "{}", p.display());
        if ma.is_symlink() {
            assert_eq!(fs::read_link(&p).unwrap(), fs::read_link(&q).unwrap());
            continue;
        }
        assert_eq!(ma.mode() & 0o7777, mb.mode() & 0o7777, "mode of {}", p.display());
        assert_eq!(ma.mtime(), mb.mtime(), "mtime of {}", p.display());
        if ma.is_file() {
            assert!(fs::read(&p).unwrap() == fs::read(&q).unwrap(), "content of {}", p.display());
        }
    }
}

fn roundtrip(fast: bool, block_size: Option<usize>, dedup: bool) -> compress::CompressStats {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    build_tree(&data);
    let archive = tmp.path().join("data.yeet");
    let stats = compress::run(&CompressOptions {
        inputs: vec![data.clone()],
        output: archive.clone(),
        level: 3,
        fast,
        threads: 4,
        block_size,
        dedup,
        progress: None,
    })
    .unwrap();
    extract::test(&archive, 4).unwrap();
    let out = tmp.path().join("out");
    extract::run(&ExtractOptions { archive, dest: out.clone(), threads: 4, progress: None }).unwrap();
    assert_same(&data, &out.join("data"));
    stats
}

#[test]
fn roundtrip_default() {
    let s = roundtrip(false, None, true);
    assert!(s.archive_bytes < s.input_bytes);
    assert_eq!(s.dedup_bytes, 100_000);
    assert!(s.blocks[format::Codec::Raw as usize] > 0, "random data should be stored raw");
}

#[test]
fn roundtrip_fast_small_blocks() {
    let s = roundtrip(true, Some(64 << 10), true);
    assert_eq!(s.blocks[format::Codec::Zstd as usize], 0);
}

#[test]
fn roundtrip_no_dedup() {
    let s = roundtrip(false, Some(4096), false);
    assert_eq!(s.dedup_bytes, 0);
}

#[test]
fn single_file_input() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("big.log");
    fs::write(&file, "x".repeat(5_000_000)).unwrap();
    let archive = tmp.path().join("big.yeet");
    compress::run(&CompressOptions {
        inputs: vec![file.clone()],
        output: archive.clone(),
        level: 1,
        fast: false,
        threads: 0,
        block_size: None,
        dedup: true,
        progress: None,
    })
    .unwrap();
    let out = tmp.path().join("out");
    extract::run(&ExtractOptions { archive, dest: out.clone(), threads: 0, progress: None }).unwrap();
    assert!(fs::read(&file).unwrap() == fs::read(out.join("big.log")).unwrap());
}

#[test]
fn detects_corruption() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("t.txt");
    fs::write(&file, "corrupt me please ".repeat(100_000)).unwrap();
    let archive = tmp.path().join("t.yeet");
    compress::run(&CompressOptions {
        inputs: vec![file],
        output: archive.clone(),
        level: 3,
        fast: false,
        threads: 2,
        block_size: None,
        dedup: true,
        progress: None,
    })
    .unwrap();
    let mut bytes = fs::read(&archive).unwrap();
    bytes[HEADER_LEN as usize + 40] ^= 0xff;
    fs::write(&archive, bytes).unwrap();
    assert!(extract::test(&archive, 2).is_err());
}

#[test]
fn rejects_path_traversal() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("evil.yeet");
    let mut bytes = MAGIC.to_vec();
    let index = Index {
        entries: vec![Entry { path: b"../evil".to_vec(), mode: 0o755, mtime_s: 0, mtime_ns: 0, kind: Kind::Dir }],
        blocks: vec![],
    };
    format::write_trailer(&mut bytes, HEADER_LEN, &index).unwrap();
    fs::write(&archive, bytes).unwrap();
    let dest = tmp.path().join("dest");
    let r = extract::run(&ExtractOptions { archive, dest, threads: 1, progress: None });
    assert!(r.is_err());
    assert!(!tmp.path().join("evil").exists());
}

#[test]
fn rejects_garbage() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("junk.yeet");
    fs::write(&archive, noise(10_000, 1)).unwrap();
    assert!(extract::test(&archive, 1).is_err());
}

#[test]
fn progress_reaches_total_and_cancel_cleans_up() {
    use std::sync::Arc;
    use yeet::progress::{self, Phase, Progress};
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    build_tree(&data);
    let archive = tmp.path().join("p.yeet");
    let opts = |p: &Arc<Progress>| CompressOptions {
        inputs: vec![data.clone()],
        output: archive.clone(),
        level: 3,
        fast: false,
        threads: 4,
        block_size: Some(64 << 10),
        dedup: true,
        progress: Some(p.clone()),
    };

    let p = Arc::new(Progress::new());
    compress::run(&opts(&p)).unwrap();
    let s = p.snapshot();
    assert_eq!(s.phase, Phase::Finishing);
    assert!(s.total_bytes > 0 && s.done_bytes == s.total_bytes);
    assert!(s.total_files > 300 && s.done_files == s.total_files);

    let px = Arc::new(Progress::new());
    extract::run(&ExtractOptions { archive: archive.clone(), dest: tmp.path().join("out"), threads: 4, progress: Some(px.clone()) }).unwrap();
    let s = px.snapshot();
    assert!(s.done_bytes == s.total_bytes && s.done_files == s.total_files);

    let pc = Arc::new(Progress::new());
    pc.cancel();
    let err = compress::run(&opts(&pc)).unwrap_err();
    assert!(progress::is_cancelled(&err));
    assert!(!archive.exists(), "cancelled compression must not leave a partial archive");
}
