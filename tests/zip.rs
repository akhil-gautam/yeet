use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use yeet::extract::{self, ExtractOptions};
use yeet::progress::Progress;
use yeet::unzip;
use zip::CompressionMethod::{Deflated, Stored};
use zip::write::SimpleFileOptions;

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

fn opts(method: zip::CompressionMethod, mode: u32) -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(method).unix_permissions(mode)
}

/// A zip with dirs, deflated + stored files, an empty file, a symlink, custom modes and macOS junk.
fn write_zip(path: &Path) -> Vec<(&'static str, Vec<u8>, u32)> {
    let files: Vec<(&'static str, Vec<u8>, u32)> = vec![
        ("root/readme.txt", b"hello zip\n".repeat(1000), 0o644),
        ("root/empty.txt", Vec::new(), 0o600),
        ("root/bin/run.sh", b"#!/bin/sh\necho hi\n".to_vec(), 0o750),
        ("root/data/random.bin", noise(3_000_000, 42), 0o644),
        ("root/data/log.txt", "a very compressible log line\n".repeat(200_000).into_bytes(), 0o644),
    ];
    let mut w = zip::ZipWriter::new(File::create(path).unwrap());
    w.add_directory("root/", opts(Stored, 0o755)).unwrap();
    w.add_directory("root/bin/", opts(Stored, 0o700)).unwrap();
    w.add_directory("root/data/", opts(Stored, 0o755)).unwrap();
    for (name, data, mode) in &files {
        let method = if name.ends_with(".bin") { Stored } else { Deflated };
        w.start_file(*name, opts(method, *mode)).unwrap();
        w.write_all(data).unwrap();
    }
    w.add_symlink("root/link", "readme.txt", opts(Stored, 0o777)).unwrap();
    w.start_file("__MACOSX/root/._readme.txt", opts(Stored, 0o644)).unwrap();
    w.write_all(b"appledouble junk").unwrap();
    w.finish().unwrap();
    files
}

fn extract_to(archive: &Path, dest: &Path) -> std::io::Result<extract::ExtractStats> {
    extract::run(&ExtractOptions { archive: archive.to_path_buf(), dest: dest.to_path_buf(), threads: 4, progress: None })
}

#[test]
fn extracts_zip_in_parallel_and_matches() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("t.zip");
    let files = write_zip(&archive);
    assert!(unzip::is_zip(&archive));

    let p = Arc::new(Progress::new());
    let out = tmp.path().join("out");
    let stats = extract::run(&ExtractOptions { archive: archive.clone(), dest: out.clone(), threads: 4, progress: Some(p.clone()) })
        .unwrap();
    for (name, data, mode) in &files {
        let path = out.join(name);
        assert!(fs::read(&path).unwrap() == *data, "content of {name}");
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, *mode, "mode of {name}");
    }
    assert_eq!(fs::read_link(out.join("root/link")).unwrap(), PathBuf::from("readme.txt"));
    assert_eq!(fs::metadata(out.join("root/bin")).unwrap().mode() & 0o7777, 0o700);
    assert!(!out.join("__MACOSX").exists(), "AppleDouble junk should be skipped");

    let s = p.snapshot();
    assert_eq!(s.done_bytes, s.total_bytes);
    assert_eq!(s.done_files, s.total_files);
    assert_eq!(s.total_files, files.len() as u64);
    assert_eq!(stats.bytes, files.iter().map(|f| f.1.len() as u64).sum::<u64>());

    let t = extract::test(&archive, 4).unwrap();
    assert_eq!(t.blocks, files.len() + 1); // files + symlink
    let (listed, _) = unzip::list(&archive).unwrap();
    assert_eq!(listed.len(), 3 + files.len() + 1);
}

#[test]
fn matches_system_unzip_on_zips_made_by_macos_zip() {
    if !Path::new("/usr/bin/zip").exists() || !Path::new("/usr/bin/unzip").exists() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("proj");
    fs::create_dir_all(src.join("src/deep")).unwrap();
    for i in 0..200 {
        fs::write(src.join(format!("src/f{i}.rs")), format!("fn f{i}() {{}}\n").repeat(i + 1)).unwrap();
    }
    fs::write(src.join("src/deep/blob.bin"), noise(2_000_000, 7)).unwrap();
    fs::write(src.join("space name.txt"), b"spaces work").unwrap();
    symlink("src/f1.rs", src.join("link")).unwrap();
    fs::set_permissions(src.join("src/f2.rs"), fs::Permissions::from_mode(0o755)).unwrap();

    let archive = tmp.path().join("proj.zip");
    let ok = Command::new("/usr/bin/zip").current_dir(tmp.path()).args(["-r", "-q", "-y", "proj.zip", "proj"]).status().unwrap();
    assert!(ok.success());

    let ours = tmp.path().join("ours");
    let theirs = tmp.path().join("theirs");
    extract_to(&archive, &ours).unwrap();
    let ok = Command::new("/usr/bin/unzip").args(["-q", archive.to_str().unwrap(), "-d", theirs.to_str().unwrap()]).status().unwrap();
    assert!(ok.success());

    let diff = Command::new("/usr/bin/diff").args(["-r", "--no-dereference"]).arg(&ours).arg(&theirs).output().unwrap();
    assert!(diff.status.success(), "differs from unzip:\n{}", String::from_utf8_lossy(&diff.stdout));
    assert_eq!(fs::metadata(ours.join("proj/src/f2.rs")).unwrap().mode() & 0o777, 0o755);
    assert_eq!(fs::read_link(ours.join("proj/link")).unwrap(), PathBuf::from("src/f1.rs"));
    // mtimes come through too (zip stores 2-second DOS times, plus UTC extended timestamps)
    let (a, b) = (fs::metadata(src.join("space name.txt")).unwrap(), fs::metadata(ours.join("proj/space name.txt")).unwrap());
    assert!((a.mtime() - b.mtime()).abs() <= 2);
}

#[test]
fn detects_crc_corruption() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("c.zip");
    let mut w = zip::ZipWriter::new(File::create(&archive).unwrap());
    w.start_file("payload.txt", opts(Stored, 0o644)).unwrap();
    w.write_all(&b"x".repeat(10_000)).unwrap();
    w.finish().unwrap();

    let mut bytes = fs::read(&archive).unwrap();
    let at = bytes.windows(100).position(|w| w.iter().all(|&b| b == b'x')).unwrap() + 50;
    bytes[at] = b'y';
    fs::write(&archive, bytes).unwrap();

    let err = extract::test(&archive, 2).unwrap_err();
    assert!(err.to_string().to_lowercase().contains("checksum"), "{err}");
    assert!(extract_to(&archive, &tmp.path().join("out")).is_err());
}

#[test]
fn refuses_path_traversal() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("evil.zip");
    let mut w = zip::ZipWriter::new(File::create(&archive).unwrap());
    w.start_file("../evil.txt", opts(Stored, 0o644)).unwrap();
    w.write_all(b"gotcha").unwrap();
    w.finish().unwrap();

    let dest = tmp.path().join("dest");
    assert!(extract_to(&archive, &dest).is_err());
    assert!(!tmp.path().join("evil.txt").exists());
}

#[test]
fn not_a_zip_falls_through_to_yeet_error() {
    let tmp = tempfile::tempdir().unwrap();
    let junk = tmp.path().join("junk.zip");
    fs::write(&junk, noise(5000, 3)).unwrap();
    assert!(!unzip::is_zip(&junk));
    assert!(extract_to(&junk, &tmp.path().join("o")).unwrap_err().to_string().contains("not a yeet archive"));
}
