//! Zero-dependency parallel map over slices using `std::thread::scope`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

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
        return items.iter().map(f).collect();
    }

    let next_idx = AtomicUsize::new(0);
    let indexed_results: Vec<Vec<(usize, R)>> = thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let next_ref = &next_idx;
            let f_ref = &f;
            handles.push(scope.spawn(move || {
                let mut local = Vec::new();
                loop {
                    let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                    if idx >= total {
                        break;
                    }
                    local.push((idx, f_ref(&items[idx])));
                }
                local
            }));
        }

        let mut all = Vec::with_capacity(workers);
        for handle in handles {
            if let Ok(chunk) = handle.join() {
                all.push(chunk);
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
