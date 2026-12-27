//! Work shared between a few threads, each with its own buffer.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::{iter, panic, thread};

/// Beyond this, more threads only cost memory.
const MAX_THREADS: usize = 64;

/// Runs `work` on the items, taken in order, and collects what it returns in no
/// particular order. A thread stops at the first `None`. With one thread
/// everything runs on the caller's. A panic in `work` reaches the caller.
pub(crate) fn map<T: Sync, R: Send>(
    items: &[T],
    threads: usize,
    buffer: usize,
    work: impl Fn(&T, &mut [u8]) -> Option<R> + Sync,
) -> Vec<R> {
    // Only hands out indices: results travel through `join`.
    let next = AtomicUsize::new(0);
    let worker = || {
        let mut space = vec![0; buffer];
        iter::from_fn(|| items.get(next.fetch_add(1, Ordering::Relaxed)))
            .map_while(|item| work(item, &mut space))
            .collect::<Vec<R>>()
    };
    match thread_count(threads, items.len()) {
        0 => Vec::new(),
        1 => worker(),
        count => thread::scope(|scope| {
            let workers: Vec<_> = (0..count).map(|_| scope.spawn(worker)).collect();
            workers
                .into_iter()
                .flat_map(|w| w.join().unwrap_or_else(|cause| panic::resume_unwind(cause)))
                .collect()
        }),
    }
}

fn thread_count(threads: usize, items: usize) -> usize {
    threads.min(MAX_THREADS).min(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_are_bounded_by_the_work_and_by_a_maximum() {
        assert_eq!(thread_count(8, 3), 3);
        assert_eq!(thread_count(8, 1000), 8);
        assert_eq!(thread_count(usize::MAX, 1000), 64);
        assert_eq!(thread_count(4, 0), 0);
    }
}
