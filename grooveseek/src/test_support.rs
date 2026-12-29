//! Shared pieces for the unit tests in `src/**`.
//!
//! `#[cfg(test)]`, so none of this is compiled into the binary or the library
//! as consumers see it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

/// A suffix that is unique across processes *and* within one process.
///
/// Every scratch path under `std::env::temp_dir()` needs one. The project does
/// not use `tempfile`, so uniqueness is ours to produce, and PID + nanos —
/// which is what most of these tests grew independently — is not enough:
/// `cargo test` runs a binary's tests on parallel threads of a **single**
/// process, so two of them can read the same nanosecond and derive the same
/// path. They then share a directory and each one's `Drop` deletes the other's
/// files, which surfaces as an unrelated test failing on a missing file.
///
/// This is not hypothetical. `tests/common/temp.rs` carries the same counter,
/// added because the collision was observed on a Windows CI runner.
///
/// The counter is process-wide, so it disambiguates the same-nanosecond case;
/// PID and nanos still separate concurrent runs and reruns.
pub fn unique_suffix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    suffix_for(std::process::id(), nanos)
}

static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The part of [`unique_suffix`] that does not read the clock.
///
/// Split out so the counter can be tested for what it is *for*. Calling
/// `unique_suffix` twice and asserting the results differ proves nothing: the
/// clock does advance between two adjacent calls on a normal machine, so that
/// assertion passes with the counter removed. Pinning `nanos` here reproduces
/// the same-nanosecond case directly, and fails without it.
fn suffix_for(pid: u32, nanos: u128) -> String {
    let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{pid}-{nanos}-{seq}")
}

/// [`unique_suffix`] applied to a scratch path directly under the temp dir.
pub fn unique_temp_path(prefix: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("{prefix}-{}", unique_suffix()))
}

/// What a thread holds, in bytes over what it held when its count began.
#[derive(Clone, Copy, Default)]
struct Tally {
    /// Signed, because memory taken before the count can be given back during it.
    now: isize,
    peak: isize,
}

thread_local! {
    /// The count [`peak_alloc_during`] has running on this thread, if any. One for each thread,
    /// because `cargo test` runs the tests of a binary side by side in one process.
    static TALLY: Cell<Option<Tally>> = const { Cell::new(None) };
}

/// The system allocator, with every call counted on a thread where [`TALLY`] is running. On any
/// other thread the only cost is reading that.
struct CountingAlloc;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

impl CountingAlloc {
    /// Adds `bytes` to the running count, if there is one.
    ///
    /// The allocator calls this, so it must not allocate and must not panic: hence `try_with`,
    /// for a thread that is ending, and an addition that cannot overflow.
    fn count(bytes: isize) {
        let _ = TALLY.try_with(|tally| {
            if let Some(Tally { now, peak }) = tally.get() {
                let now = now.saturating_add(bytes);
                let peak = peak.max(now);
                tally.set(Some(Tally { now, peak }));
            }
        });
    }
}

// SAFETY: every call goes to `System` with the arguments it came with, and what `System` returns
// is returned as it is. `count` does not unwind. A `Layout` is never over `isize::MAX` bytes, nor
// may a caller ask `realloc` for more, so the casts keep the value.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded from the caller.
        let block = unsafe { System.alloc(layout) };
        if !block.is_null() {
            Self::count(layout.size() as isize);
        }
        block
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded from the caller.
        let block = unsafe { System.alloc_zeroed(layout) };
        if !block.is_null() {
            Self::count(layout.size() as isize);
        }
        block
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        // SAFETY: forwarded from the caller.
        unsafe { System.dealloc(block, layout) };
        Self::count(-(layout.size() as isize));
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded from the caller.
        let moved = unsafe { System.realloc(block, layout, new_size) };
        if !moved.is_null() {
            Self::count(new_size as isize - layout.size() as isize);
        }
        moved
    }
}

/// Runs `f`, and returns with its result the most memory this thread held at once while it ran,
/// in bytes over what it held when `f` started.
///
/// What `f` has other threads do is not in it. Calls do not nest.
pub fn peak_alloc_during<T>(f: impl FnOnce() -> T) -> (T, usize) {
    /// Ends the count, also where `f` panics.
    struct Stop;
    impl Drop for Stop {
        fn drop(&mut self) {
            TALLY.set(None);
        }
    }

    let _stop = Stop;
    TALLY.set(Some(Tally::default()));
    let result = f();
    let tally = TALLY.take().expect("a call within `f` ended this count");
    // The peak starts at 0 and only rises.
    (result, tally.peak.unsigned_abs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint::black_box;

    /// The property the counter exists for, with the clock pinned so the case
    /// actually arises. Without the counter this fails; with `unique_suffix`
    /// instead of `suffix_for` it would pass either way, since the real clock
    /// advances between two adjacent calls.
    #[test]
    fn same_pid_and_same_nanosecond_still_differ() {
        let a = suffix_for(4242, 99);
        let b = suffix_for(4242, 99);
        assert_ne!(a, b, "a repeated clock reading collided");
    }

    #[test]
    fn successive_suffixes_differ() {
        assert_ne!(unique_suffix(), unique_suffix());
    }

    /// Same across threads, which is how `cargo test` actually runs them.
    #[test]
    fn concurrent_suffixes_are_all_distinct() {
        let handles: Vec<_> = (0..8)
            .map(|_| std::thread::spawn(|| (0..64).map(|_| unique_suffix()).collect::<Vec<_>>()))
            .collect();
        let all: Vec<String> = handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect();
        let unique: std::collections::HashSet<&String> = all.iter().collect();
        assert_eq!(
            unique.len(),
            all.len(),
            "collision among {} suffixes",
            all.len()
        );
    }

    #[test]
    fn temp_path_carries_the_prefix_and_lands_in_the_temp_dir() {
        let p = unique_temp_path("groove-probe");
        assert!(p.starts_with(std::env::temp_dir()));
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        assert!(name.starts_with("groove-probe-"), "unexpected name: {name}");
        assert_ne!(unique_temp_path("groove-probe"), p);
    }

    // `black_box` in the three tests below: an optimized build may leave out a buffer that
    // nobody reads.

    #[test]
    fn peak_alloc_sees_a_buffer_that_is_gone_at_the_end() {
        let ((), peak) = peak_alloc_during(|| drop(black_box(Vec::<u8>::with_capacity(1 << 20))));
        assert!(peak >= 1 << 20, "{peak}");
    }

    /// A vector grows by resizing the block it has, not by asking for a new one.
    #[test]
    fn peak_alloc_sees_a_vec_grow() {
        let ((), peak) = peak_alloc_during(|| {
            let mut grown: Vec<u64> = Vec::new();
            for i in 0..1 << 17 {
                grown.push(i);
            }
            drop(black_box(grown));
        });
        assert!(peak >= 1 << 20, "{peak}");
    }

    /// The other thread takes its buffer after the count has begun and holds it until the count
    /// is over, so a count of the whole process would include it.
    #[test]
    fn peak_alloc_ignores_other_threads() {
        let turn = std::sync::Barrier::new(2);
        let peak = std::thread::scope(|s| {
            s.spawn(|| {
                turn.wait();
                let held = black_box(vec![1u8; 8 << 20]);
                turn.wait();
                turn.wait();
                drop(held);
            });
            let ((), peak) = peak_alloc_during(|| {
                turn.wait();
                turn.wait();
                drop(black_box(vec![1u8; 1024]));
            });
            turn.wait();
            peak
        });
        assert!(peak < 1 << 20, "{peak}");
    }
}
