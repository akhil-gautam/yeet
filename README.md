<p align="center"><img src="gui/assets/icon.png" width="112" alt="yeet icon"></p>

<h1 align="center">yeet</h1>

<p align="center">A block-parallel archiver in Rust that uses every CPU core to compress <i>and</i> extract, with a native macOS app.<br>
<a href="https://akhil-gautam.github.io/yeet/">Design preview</a></p>

<p align="center"><img src="docs/screenshots/idle.png" width="820" alt="yeet app, ready to compress"></p>

| Compressing | Done |
|---|---|
| ![Compressing](docs/screenshots/running.png) | ![Compressed](docs/screenshots/done.png) |

## Build

Needs a recent stable Rust. The CLI runs on macOS and Linux; the app is macOS only and needs no Xcode.

```bash
cargo build --release                  # CLI: target/release/yeet
scripts/bundle-macos.sh --install      # macOS app → /Applications/yeet.app
```

## CLI

```bash
yeet c myfolder                        # → myfolder.yeet
yeet c a.txt b/ -o stuff.yeet          # several inputs
yeet c myfolder --fast                 # LZ4 only, fastest
yeet c myfolder -l 9                   # zstd level 1–22 (default 3)
yeet x myfolder.yeet -C dest/          # extract
yeet l myfolder.yeet                   # list
yeet t myfolder.yeet                   # verify checksums

yeet x backup.zip -C dest/             # .zip works too, extracted in parallel
```

## App

- Drop files or folders to compress. Drop a `.yeet` or `.zip` to extract.
- Fast, Balanced and Small presets; dedup toggle; live progress; cancel with `esc`.
- Opens `.yeet` files from Finder and shows up under Open With for `.zip`.
- Never overwrites: picks `name 2.yeet` or a new folder when a name is taken.

## Performance

Apple M5 (10 cores), warm cache, `hyperfine`.

**Folder (1.3 GB, 66k files)**

| Tool | Compress | Size | Extract |
|---|---|---|---|
| **yeet** | **0.80 s** | **179 MiB** | **1.85 s** |
| tar \| zstd -T0 -3 | 2.70 s | 194 MiB | 4.77 s |
| tar \| lz4 -T0 | 2.86 s | 324 MiB | 4.68 s |
| aa (lzfse) | 4.02 s | 208 MiB | 2.64 s |

**Single file (1.2 GB of text)**

| Tool | Compress | Size | Decompress |
|---|---|---|---|
| **yeet** | **141 ms** | 73.5 MiB | **167 ms** |
| zstd -T0 -3 | 162 ms | 71.0 MiB | 314 ms |
| lz4 -T0 | 259 ms | 167.9 MiB | 327 ms |

**Zip extraction (4 GB zip, 10 GB unpacked, Deflate)**

| Tool | Extract |
|---|---|
| **yeet x** | **5.0 s** |
| ditto -x -k (Finder) | 11.2 s |
| unzip | 41.7 s |

## How it works

- **Independent blocks + an index**, so extraction decompresses all blocks at once.
- **Per-block codec**: an LZ4 probe picks raw, LZ4 or zstd, so already-compressed data isn't recompressed.
- **Dedup**: identical content is stored once (xxh3-128, confirmed byte-for-byte).
- **Small files are bundled** into shared blocks, grouped by extension.
- **Parallel I/O**: parallel directory walk, and each worker reads and writes its own files.
- **Safe extraction**: every block is checksummed (xxh3-64, CRC-32 for zips), absolute paths and `..` are refused, and files open with `O_NOFOLLOW`.

Trade-off: blocks can't reference each other, so a single file ends up a few percent larger than with single-stream zstd.

```text
header   "YEET" 0x01 0 0 0
blocks   compressed blocks, in completion order
index    zstd: entries (path, mode, mtime, kind, extents) + block table
footer   index_offset | index_comp_len | index_raw_len | "TEEY\x01END"
```

## Limitations

- Unix only. No xattrs, ACLs, hard links or sparse files yet.
- Encrypted zips aren't supported.
- The desktop app is macOS only.

## License

[MIT](LICENSE)
