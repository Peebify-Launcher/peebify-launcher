// ------------ Benchmark Allocations ------------
// Tests track the largest request on the current thread. Allocation benchmarks also count requests and live bytes
// across worker threads. The application never installs this allocator.

use std::alloc::{GlobalAlloc, Layout, System};
#[cfg(feature = "bench-alloc")]
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[global_allocator]
static ALLOCATOR: Counting = Counting;

struct Counting;

thread_local! {
    pub(crate) static LARGEST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(feature = "bench-alloc")]
static CALLS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "bench-alloc")]
static BYTES: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "bench-alloc")]
static LIVE: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "bench-alloc")]
static PEAK: AtomicU64 = AtomicU64::new(0);

// Records successful requests without allocating inside the allocator.
fn acquired(size: usize) {
    let _ = LARGEST.try_with(|largest| largest.set(largest.get().max(size)));
    #[cfg(feature = "bench-alloc")]
    record(size as u64);
}

// Counts all successful allocations made by the test and its worker threads.
#[cfg(feature = "bench-alloc")]
fn record(size: u64) {
    CALLS.fetch_add(1, Relaxed);
    BYTES.fetch_add(size, Relaxed);
    let held = LIVE.fetch_add(size, Relaxed) + size;
    PEAK.fetch_max(held, Relaxed);
}

// SAFETY: Every pointer and layout is passed unchanged to the same system allocator and no pointer is dereferenced.
unsafe impl GlobalAlloc for Counting {
    // Counts successful allocations of uninitialized memory.
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = System.alloc(layout);
        if !ptr.is_null() {
            acquired(layout.size());
        }
        ptr
    }

    // Preserves the system allocator's zeroing behavior.
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = System.alloc_zeroed(layout);
        if !ptr.is_null() {
            acquired(layout.size());
        }
        ptr
    }

    // Accounts for the returned block without counting the old allocation twice.
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let next = System.realloc(ptr, layout, size);
        if !next.is_null() {
            #[cfg(feature = "bench-alloc")]
            LIVE.fetch_sub(layout.size() as u64, Relaxed);
            acquired(size);
        }
        next
    }

    // Removes the block from the live byte count before returning it to the system.
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        #[cfg(feature = "bench-alloc")]
        LIVE.fetch_sub(layout.size() as u64, Relaxed);
        System.dealloc(ptr, layout);
    }
}

#[cfg(feature = "bench-alloc")]
pub(crate) struct Sample {
    calls: u64,
    bytes: u64,
    held: u64,
}

#[cfg(feature = "bench-alloc")]
impl Sample {
    // Takes a process-wide baseline before the measured work begins.
    pub(crate) fn start() -> Self {
        let held = LIVE.load(Relaxed);
        PEAK.store(held, Relaxed);
        Self { calls: CALLS.load(Relaxed), bytes: BYTES.load(Relaxed), held }
    }

    // Reports total requests and the high water mark above the initial live byte count.
    pub(crate) fn finish(self, name: &str) {
        let calls = CALLS.load(Relaxed) - self.calls;
        let bytes = BYTES.load(Relaxed) - self.bytes;
        let peak = PEAK.load(Relaxed).saturating_sub(self.held);
        println!("{name} allocations={calls} requested_bytes={bytes} peak_growth_bytes={peak}");
    }
}
