//! Lock-free progress reporting and cancellation, for UIs that poll.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Walking directories / reading the index.
    Scanning,
    /// Compressing or extracting data.
    Working,
    /// Writing the index or applying metadata.
    Finishing,
}

#[derive(Default, Debug)]
pub struct Progress {
    total_bytes: AtomicU64,
    done_bytes: AtomicU64,
    total_files: AtomicU64,
    done_files: AtomicU64,
    phase: AtomicU8,
    cancelled: AtomicBool,
}

#[derive(Clone, Copy, Debug)]
pub struct Snapshot {
    pub phase: Phase,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub total_files: u64,
    pub done_files: u64,
}

impl Snapshot {
    /// 0.0..=1.0
    pub fn fraction(&self) -> f32 {
        if self.total_bytes == 0 {
            return if self.phase == Phase::Finishing { 1.0 } else { 0.0 };
        }
        (self.done_bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32
    }
}

impl Progress {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask the running operation to stop as soon as possible.
    pub fn cancel(&self) {
        self.cancelled.store(true, Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Relaxed)
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            phase: match self.phase.load(Relaxed) {
                0 => Phase::Scanning,
                1 => Phase::Working,
                _ => Phase::Finishing,
            },
            total_bytes: self.total_bytes.load(Relaxed),
            done_bytes: self.done_bytes.load(Relaxed),
            total_files: self.total_files.load(Relaxed),
            done_files: self.done_files.load(Relaxed),
        }
    }

    #[doc(hidden)]
    pub fn set_phase(&self, p: Phase) {
        self.phase.store(p as u8, Relaxed);
    }

    #[doc(hidden)]
    pub fn set_totals(&self, bytes: u64, files: u64) {
        self.total_bytes.store(bytes, Relaxed);
        self.total_files.store(files, Relaxed);
    }

    #[doc(hidden)]
    pub fn add(&self, bytes: u64, files: u64) {
        self.done_bytes.fetch_add(bytes, Relaxed);
        if files > 0 {
            self.done_files.fetch_add(files, Relaxed);
        }
    }

    pub(crate) fn check(&self) -> io::Result<()> {
        if self.is_cancelled() { Err(cancelled()) } else { Ok(()) }
    }
}

/// The error returned when an operation is cancelled.
pub fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}

/// True if this error means the operation was cancelled.
pub fn is_cancelled(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::Interrupted && e.to_string() == "cancelled"
}
