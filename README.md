# yeet

**Yeet your bytes.** A block-parallel archiver in Rust that keeps every CPU core busy, for compression *and* extraction.

```bash
cargo build --release                 # binary: target/release/yeet

yeet c myfolder                       # → myfolder.yeet
yeet c a.txt b/ c/ -o stuff.yeet      # several inputs
yeet c myfolder --fast                # max speed (LZ4 only)
yeet c myfolder -l 9                  # smaller (zstd level for compressible blocks, 1–22)
yeet x myfolder.yeet -C dest/         # extract
yeet l myfolder.yeet                  # list
yeet t myfolder.yeet                  # verify every checksum

yeet x backup.zip -C dest/            # zips too: entries extracted on all cores
yeet t backup.zip                     # verify every CRC in parallel
yeet l backup.zip
```

### Zip extraction

`yeet x`, `t` and `l` also handle `.zip` files (detected by content, not by extension). A zip compresses each entry separately and keeps a central directory, so yeet parses the directory once and extracts entries on every core at the same time, biggest first. Supported: Deflate, Deflate64, zstd and stored entries, plus Zip64. Every CRC-32 is verified, entries can't inflate past their declared size, paths can't escape the destination, and macOS `__MACOSX/` metadata is skipped. Encrypted zips aren't supported. A single entry still decompresses on one core, so one huge file sets a lower bound on the total time.

## Desktop app

A native macOS app built with [GPUI](https://github.com/zed-industries/gpui) (Zed's GPU-accelerated UI framework), in `gui/`.

```bash
scripts/bundle-macos.sh             # → target/release/yeet.app
scripts/bundle-macos.sh --install   # also installs it in /Applications
cargo run -p yeet-gui               # run without bundling
```

- Drop files or folders to compress, or drop a `.yeet` or `.zip` file to extract it. You can also click to choose, or press ⌘O.
- Fast / Balanced / Small presets and a dedup toggle. Live progress (speed, files, time left) and Cancel.
- Double-clicking a `.yeet` file in Finder opens it in the app and extracts it. yeet also appears under Open With for `.zip` files, without becoming the default.
- Never overwrites anything: archives become `name.yeet` or `name 2.yeet`, and an archive extracts next to itself only if its top-level name is free. Otherwise it goes into a new folder.
- `cargo run -p yeet-gui --example snapshot -- <dir>` renders every screen offscreen to PNGs. `--example icon` redraws the app icon.

Build notes: no Xcode is needed. `gpui_platform`'s `runtime_shaders` feature compiles the Metal shaders at launch. The `font-kit` feature is required, or GPUI renders no text on macOS.

## Why it's fast

| Bottleneck in `tar \| zstd -T0` | What yeet does |
|---|---|
| `tar` reads files one at a time on one thread | Parallel directory walk (jwalk) + parallel stat + every worker reads its own files |
| zstd/pigz output decompresses on one core | Independent blocks + an index → extraction decompresses all blocks in parallel |
| Already-compressed data (JPEG, video, zip) burns CPU | Each block is probed with LZ4 on 3×16 KiB samples; incompressible blocks are stored raw |
| One codec for everything | Per block: raw / LZ4 (low-gain data) / zstd (everything else) |
| Duplicate files stored again | Content dedup: xxh3-128 key, confirmed byte-for-byte before reusing |
| Small files compress poorly alone | Small files are bundled into shared blocks, grouped by extension |
| Extraction does many syscalls per file | Single-block files: one `open` does create + write + `fchmod` + `futimens` |

Block size is chosen automatically (≈8 blocks per core, 256 KiB–4 MiB), or set it with `--block-size <KiB>`.

## Benchmarks

Apple M5 (10 cores), warm cache, `hyperfine`, December 2026.

**Folder: Rust toolchain, 1.3 GB, 66k files**

| Tool | Compress | Size | Extract |
|---|---|---|---|
| **yeet** | **0.80 s** | **179 MiB** | **1.85 s** |
| yeet --fast | 0.78 s | 305 MiB | 1.85 s |
| tar \| zstd -T0 -3 | 2.70 s | 194 MiB | 4.77 s |
| tar \| lz4 -T0 | 2.86 s | 324 MiB | 4.68 s |
| aa (lzfse) | 4.02 s | 208 MiB | 2.64 s |
| aa (lz4) | 3.60 s | 326 MiB | 2.83 s |

**Single file: 1.2 GB of text**

| Tool | Compress | Size | Decompress |
|---|---|---|---|
| **yeet** | **141 ms** | 73.5 MiB | **167 ms** |
| yeet -l 1 | 124 ms | 88.6 MiB | |
| zstd -T0 -3 | 162 ms | 71.0 MiB | 314 ms |
| zstd -T0 -1 | 149 ms | 88.1 MiB | |
| lz4 -T0 | 259 ms | 167.9 MiB | 327 ms |

**Zip extraction: a real 4.0 GB zip (10.3 GB, 18,275 entries, Deflate)**

| Tool | Extract | Verify CRCs only |
|---|---|---|
| **yeet x / yeet t** | **5.0 s** | **1.8 s** |
| ditto -x -k (what Finder uses) | 11.2 s | |
| unzip -q | 41.7 s | |

Output was byte-identical to `ditto`'s. Two things made the difference. First, a shared largest-first work queue: rayon's chunk splitting left all the big entries queued on one thread. Second, a 1 MiB read-ahead per worker: the zip reader's 8 KiB reads were turning into millions of contending `pread` calls.

Trade-off: independent blocks can't refer back to earlier blocks, so on a single file yeet is a few percent larger than single-stream zstd at the same level.

## Format

```text
header   "YEET" 0x01 0 0 0
blocks   independent compressed blocks (written in completion order)
index    zstd-compressed: entries (path, mode, mtime, kind, extents) + block table
footer   index_offset | index_comp_len | index_raw_len | "TEEY\x01END"
```

Each block records its codec, sizes and an xxh3-64 checksum of the uncompressed data. A file is a list of `(block, offset, len)` extents, so several files can share a block, and duplicated content is stored once.

Extraction validates every offset in the index, refuses absolute paths and `..`, opens files with `O_NOFOLLOW` and creates symlinks last, so a malicious archive can't write outside the destination.

## Limitations / ideas

- Unix only (macOS, Linux). No xattrs, ACLs, hard-link preservation or sparse files yet.
- The whole index is held in memory (fine up to millions of files).
- The desktop app is macOS only for now.
- Ideas: a shared zstd dictionary for small-file bundles, `--level` presets, streaming to stdout, extracting single paths.
