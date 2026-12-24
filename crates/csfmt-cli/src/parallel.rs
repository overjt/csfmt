//! Zero-dependency parallel map over slices using `std::thread::scope`.

use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

/// Stack reserved for every worker thread. Pages are committed on demand, so this only
/// costs address space; it lets deeply nested syntax trees be walked recursively.
pub const WORKER_STACK_SIZE: usize = 64 * 1024 * 1024;

/// Stack the parser may use on a worker thread; the rest is headroom for the formatter's
/// recursive passes over the resulting tree.
const WORKER_PARSER_STACK_BUDGET: usize = WORKER_STACK_SIZE / 2;

/// Runs `f` with the parser stack budget of a large-stack worker thread.
fn with_worker_budget<R>(f: impl FnOnce() -> R) -> R {
    csfmt_syntax::set_thread_stack_budget(WORKER_PARSER_STACK_BUDGET);
    f()
}

/// Runs `f` on a new thread with [`WORKER_STACK_SIZE`] stack and returns its result,
/// re-raising any panic on the calling thread.
pub fn run_with_large_stack<R, F>(f: F) -> R
where
    R: Send,
    F: FnOnce() -> R + Send,
{
    thread::scope(|scope| {
        let handle = thread::Builder::new()
            .stack_size(WORKER_STACK_SIZE)
            .spawn_scoped(scope, || with_worker_budget(f));
        match handle {
            Ok(handle) => handle
                .join()
                .unwrap_or_else(|payload| panic::resume_unwind(payload)),
            Err(err) => panic!("failed to spawn worker thread: {err}"),
        }
    })
}

/// Runs `f`, converting a panic into `Err(message)` so one bad input never takes down
/// (or silently drops) the rest of a batch.
pub fn catch_panic<R>(f: impl FnOnce() -> R) -> Result<R, String> {
    panic::catch_unwind(AssertUnwindSafe(f)).map_err(|payload| {
        payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic".to_string())
    })
}

/// Returns the effective worker thread count, honoring an explicit `--jobs` override
/// or falling back to `std::thread::available_parallelism()`.
pub fn effective_jobs(requested: Option<usize>) -> usize {
    match requested {
        Some(n) if n > 0 => n,
        _ => thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1),
    }
}

/// Executes `f` over every item in `items` across up to `jobs` worker threads,
/// returning results in the exact original input order.
pub fn parallel_map<T, R, F>(items: &[T], jobs: usize, f: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    let total = items.len();
    if total == 0 {
        return Vec::new();
    }

    let workers = jobs.max(1).min(total);
    if workers == 1 {
        return run_with_large_stack(|| items.iter().map(&f).collect());
    }

    let next_idx = AtomicUsize::new(0);
    let indexed_results: Vec<Vec<(usize, R)>> = thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let next_ref = &next_idx;
            let f_ref = &f;
            let spawned = thread::Builder::new()
                .stack_size(WORKER_STACK_SIZE)
                .spawn_scoped(scope, move || {
                csfmt_syntax::set_thread_stack_budget(WORKER_PARSER_STACK_BUDGET);
                let mut local = Vec::new();
                loop {
                    let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                    if idx >= total {
                        break;
                    }
                    local.push((idx, f_ref(&items[idx])));
                }
                local
            });
            match spawned {
                Ok(handle) => handles.push(handle),
                Err(err) => panic!("failed to spawn worker thread: {err}"),
            }
        }

        // A panicking worker must never silently drop its results: re-raise it.
        let mut all = Vec::with_capacity(workers);
        for handle in handles {
            match handle.join() {
                Ok(chunk) => all.push(chunk),
                Err(payload) => panic::resume_unwind(payload),
            }
        }
        all
    });

    let mut combined: Vec<(usize, R)> = Vec::with_capacity(total);
    for chunk in indexed_results {
        combined.extend(chunk);
    }
    combined.sort_by_key(|(idx, _)| *idx);
    combined.into_iter().map(|(_, r)| r).collect()
}
