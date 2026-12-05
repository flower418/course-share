//! Run independent blocking jobs (HTTP requests) on a few threads at once.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// Lets live benchmarks compare against the old one-at-a-time behaviour.
#[cfg(test)]
pub static FORCE_SERIAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `items.iter().map(f).collect()`, but with up to `limit` calls running in
/// parallel. Results keep the order of `items`.
pub fn map_limit<T, R, F>(items: &[T], limit: usize, f: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    #[cfg(test)]
    let limit = if FORCE_SERIAL.load(Ordering::Relaxed) { 1 } else { limit };
    let workers = limit.max(1).min(items.len());
    if workers <= 1 {
        return items.iter().map(f).collect();
    }
    let next = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<R>>> = items.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(item) = items.get(index) else { break };
                let value = f(item);
                *results[index].lock().unwrap_or_else(|p| p.into_inner()) = Some(value);
            });
        }
    });
    results
        .into_iter()
        .map(|slot| {
            slot.into_inner()
                .unwrap_or_else(|p| p.into_inner())
                .expect("every item is processed")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn keeps_order_and_runs_in_parallel() {
        let items: Vec<u64> = (0..8).collect();
        let started = Instant::now();
        let out = map_limit(&items, 8, |n| {
            std::thread::sleep(Duration::from_millis(100));
            n * 2
        });
        assert_eq!(out, vec![0, 2, 4, 6, 8, 10, 12, 14]);
        assert!(started.elapsed() < Duration::from_millis(400));
    }

    #[test]
    fn handles_empty_and_single() {
        let empty: Vec<u8> = Vec::new();
        assert!(map_limit(&empty, 4, |n| *n).is_empty());
        assert_eq!(map_limit(&[7u8], 4, |n| *n + 1), vec![8]);
    }
}
