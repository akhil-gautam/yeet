use clap::{Parser, Subcommand};
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use yeet::compress::{self, CompressOptions};
use yeet::extract::{self, ExtractOptions};
use yeet::format::{self, Codec, Kind};
use yeet::util::human;

#[derive(Parser)]
#[command(name = "yeet", version, about = "Yeet your bytes. A block-parallel archiver that uses every CPU core.")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Compress files and directories into a .yeet archive
    #[command(visible_alias = "c")]
    Compress {
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
        /// Output archive (default: <input>.yeet, or archive.yeet for several inputs)
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// zstd level for compressible blocks (1 = fastest, 22 = smallest)
        #[arg(short, long, default_value_t = 3, value_parser = clap::value_parser!(i32).range(1..=22))]
        level: i32,
        /// Maximum speed: LZ4 for every compressible block
        #[arg(long)]
        fast: bool,
        /// Worker threads (0 = all cores)
        #[arg(short = 'j', long, default_value_t = 0)]
        threads: usize,
        /// Block size in KiB (default: picked from input size and core count)
        #[arg(long, value_name = "KIB")]
        block_size: Option<usize>,
        /// Don't store identical content only once
        #[arg(long)]
        no_dedup: bool,
        /// Overwrite the output if it exists
        #[arg(short, long)]
        force: bool,
    },
    /// Extract a .yeet or .zip archive (zip entries are extracted in parallel)
    #[command(visible_alias = "x")]
    Extract {
        archive: PathBuf,
        /// Destination directory
        #[arg(short = 'C', long, default_value = ".")]
        dest: PathBuf,
        #[arg(short = 'j', long, default_value_t = 0)]
        threads: usize,
    },
    /// List a .yeet or .zip archive's contents
    #[command(visible_alias = "l")]
    List { archive: PathBuf },
    /// Verify every checksum (.yeet blocks or .zip CRCs) without extracting
    #[command(visible_alias = "t")]
    Test {
        archive: PathBuf,
        #[arg(short = 'j', long, default_value_t = 0)]
        threads: usize,
    },
}

fn rate(bytes: u64, secs: f64) -> String {
    format!("{}/s", human((bytes as f64 / secs.max(1e-9)) as u64))
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("yeet: error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> io::Result<()> {
    match cli.cmd {
        Cmd::Compress { inputs, output, level, fast, threads, block_size, no_dedup, force } => {
            let output = output.unwrap_or_else(|| match (inputs.len(), inputs[0].file_name()) {
                (1, Some(name)) => PathBuf::from(format!("{}.yeet", name.to_string_lossy())),
                _ => PathBuf::from("archive.yeet"),
            });
            if output.exists() && !force {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} already exists (use -f to overwrite)", output.display()),
                ));
            }
            let s = compress::run(&CompressOptions {
                inputs,
                output: output.clone(),
                level,
                fast,
                threads,
                block_size: block_size.map(|k| k * 1024),
                dedup: !no_dedup,
                progress: None,
            })?;
            let secs = s.elapsed.as_secs_f64();
            let pct = 100.0 * s.archive_bytes as f64 / s.input_bytes.max(1) as f64;
            eprintln!(
                "yeeted {} files: {} → {} ({pct:.1}%) in {secs:.2}s · {} on {} threads",
                s.files,
                human(s.input_bytes),
                human(s.archive_bytes),
                rate(s.input_bytes, secs),
                s.threads,
            );
            eprintln!(
                "  {} · blocks of {}: {} zstd, {} lz4, {} raw · dedup saved {}",
                output.display(),
                human(s.block_size as u64),
                s.blocks[Codec::Zstd as usize],
                s.blocks[Codec::Lz4 as usize],
                s.blocks[Codec::Raw as usize],
                human(s.dedup_bytes),
            );
        }
        Cmd::Extract { archive, dest, threads } => {
            let s = extract::run(&ExtractOptions { archive, dest, threads, progress: None })?;
            let secs = s.elapsed.as_secs_f64();
            eprintln!(
                "unyeeted {} entries ({}) in {secs:.2}s · {}",
                s.entries,
                human(s.bytes),
                rate(s.bytes, secs)
            );
        }
        Cmd::Test { archive, threads } => {
            let s = extract::test(&archive, threads)?;
            let secs = s.elapsed.as_secs_f64();
            eprintln!(
                "ok: {} blocks, {} verified in {secs:.2}s · {}",
                s.blocks,
                human(s.bytes),
                rate(s.bytes, secs)
            );
        }
        Cmd::List { archive } => list(&archive)?,
    }
    Ok(())
}

fn mode_str(mode: u32) -> String {
    let mut s = String::with_capacity(9);
    for shift in [6, 3, 0] {
        let m = mode >> shift;
        s.push(if m & 4 != 0 { 'r' } else { '-' });
        s.push(if m & 2 != 0 { 'w' } else { '-' });
        s.push(if m & 1 != 0 { 'x' } else { '-' });
    }
    s
}

fn list(archive: &PathBuf) -> io::Result<()> {
    if yeet::unzip::is_zip(archive) {
        return list_zip(archive);
    }
    let f = File::open(archive)?;
    let archive_bytes = f.metadata()?.len();
    let (index, _) = format::read_index(&f)?;
    let mut out = BufWriter::new(io::stdout().lock());
    let (mut files, mut total) = (0u64, 0u64);
    for e in &index.entries {
        let path = String::from_utf8_lossy(&e.path);
        let (t, size) = match &e.kind {
            Kind::Dir => ('d', 0),
            Kind::File { size, .. } => {
                files += 1;
                total += size;
                ('-', *size)
            }
            Kind::Symlink { .. } => ('l', 0),
        };
        write!(out, "{t}{} {size:>12}  {path}", mode_str(e.mode))?;
        if let Kind::Symlink { target } = &e.kind {
            write!(out, " -> {}", String::from_utf8_lossy(target))?;
        }
        writeln!(out)?;
    }
    let mut counts = [0u64; 3];
    for b in &index.blocks {
        counts[b.codec as usize] += 1;
    }
    writeln!(
        out,
        "\n{} entries, {files} files, {} → {} ({:.1}%) · blocks: {} zstd, {} lz4, {} raw",
        index.entries.len(),
        human(total),
        human(archive_bytes),
        100.0 * archive_bytes as f64 / total.max(1) as f64,
        counts[Codec::Zstd as usize],
        counts[Codec::Lz4 as usize],
        counts[Codec::Raw as usize],
    )?;
    out.flush()
}

fn list_zip(archive: &PathBuf) -> io::Result<()> {
    let (entries, archive_bytes) = yeet::unzip::list(archive)?;
    let mut out = BufWriter::new(io::stdout().lock());
    let (mut files, mut total) = (0u64, 0u64);
    for e in &entries {
        if e.kind == '-' {
            files += 1;
            total += e.size;
        }
        writeln!(out, "{}{} {:>12}  {}", e.kind, mode_str(e.mode), e.size, e.path)?;
    }
    writeln!(
        out,
        "\n{} entries, {files} files, {} → {} ({:.1}%) · zip",
        entries.len(),
        human(total),
        human(archive_bytes),
        100.0 * archive_bytes as f64 / total.max(1) as f64,
    )?;
    out.flush()
}
