//! yeet: a block-parallel archiver that uses every CPU core.
//!
//! Files are split into independent blocks (small files are bundled together),
//! each block is compressed on its own core with an adaptively chosen codec
//! (raw / LZ4 / zstd), identical content is stored once, and an index at the end
//! of the archive lets extraction decompress all blocks in parallel too.

pub mod codec;
pub mod compress;
pub mod extract;
pub mod format;
pub mod progress;
pub mod unzip;
pub mod util;
