//! Threads for file work. Everything here blocks until the work is done.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

/// Enough to keep a disk busy. More threads mostly wait for each other in the kernel.
const MAX_THREADS: usize = 8;

fn threads() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |cores| cores.get());
    cores.clamp(2, MAX_THREADS)
}

/// Runs `work` on every item and returns the results in the order of the items.
pub fn map<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    if items.len() <= 1 {
        return items.iter().map(work).collect();
    }
    let threads = threads().min(items.len());
    let next = AtomicUsize::new(0);
    let run = || {
        let mut results = Vec::new();
        while let Some((at, item)) = next_item(items, &next) {
            results.push((at, work(item)));
        }
        results
    };
    let mut results: Vec<(usize, R)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads).map(|_| scope.spawn(run)).collect();
        workers.into_iter().flat_map(join).collect()
    });
    results.sort_unstable_by_key(|(at, _)| *at);
    results.into_iter().map(|(_, result)| result).collect()
}

fn next_item<'a, T>(items: &'a [T], next: &AtomicUsize) -> Option<(usize, &'a T)> {
    let at = next.fetch_add(1, Ordering::Relaxed);
    items.get(at).map(|item| (at, item))
}

fn join<R>(worker: std::thread::ScopedJoinHandle<'_, R>) -> R {
    worker
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

struct Queue<J> {
    jobs: Vec<J>,
    running: usize,
}

/// Runs `visit` on `first` and on every job that a visit adds, in no fixed order.
pub fn walk<J: Send, R: Send>(first: J, visit: impl Fn(J, &mut Vec<J>) -> R + Sync) -> Vec<R> {
    let queue = Mutex::new(Queue {
        jobs: vec![first],
        running: 0,
    });
    let changed = Condvar::new();
    let run = || {
        let mut results = Vec::new();
        while let Some(job) = take_job(&queue, &changed) {
            let mut turn = Turn {
                queue: &queue,
                changed: &changed,
                added: Vec::new(),
            };
            results.push(visit(job, &mut turn.added));
        }
        results
    };
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads()).map(|_| scope.spawn(run)).collect();
        workers.into_iter().flat_map(join).collect()
    })
}

/// Waits for a job; `None` when no job is left and none can come.
fn take_job<J>(queue: &Mutex<Queue<J>>, changed: &Condvar) -> Option<J> {
    let mut state = lock(queue);
    loop {
        if let Some(job) = state.jobs.pop() {
            state.running += 1;
            return Some(job);
        }
        if state.running == 0 {
            return None;
        }
        state = changed.wait(state).unwrap_or_else(PoisonError::into_inner);
    }
}

fn lock<J>(queue: &Mutex<Queue<J>>) -> MutexGuard<'_, Queue<J>> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Ends a job on drop, so a panic in one worker does not leave the others waiting.
struct Turn<'a, J> {
    queue: &'a Mutex<Queue<J>>,
    changed: &'a Condvar,
    added: Vec<J>,
}

impl<J> Drop for Turn<'_, J> {
    fn drop(&mut self) {
        let mut state = lock(self.queue);
        state.running -= 1;
        state.jobs.append(&mut self.added);
        if state.running == 0 || !state.jobs.is_empty() {
            self.changed.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_keeps_the_order() {
        let items: Vec<usize> = (0..1000).collect();
        let doubled = map(&items, |n| n * 2);
        assert!(doubled.iter().enumerate().all(|(at, n)| *n == at * 2));
        assert_eq!(map(&[] as &[usize], |n| *n), Vec::<usize>::new());
    }

    #[test]
    fn walk_visits_every_added_job() {
        let mut seen = walk(1_u32, |n, added| {
            if n < 512 {
                added.extend([n * 2, n * 2 + 1]);
            }
            n
        });
        seen.sort_unstable();
        assert_eq!(seen, (1..1024).collect::<Vec<u32>>());
    }

    #[test]
    fn a_panic_ends_the_walk() {
        let result = std::panic::catch_unwind(|| {
            walk(0_u32, |n, added| {
                added.extend((n < 50).then_some(n + 1));
                assert!(n != 20, "stop");
            })
        });
        assert!(result.is_err());
    }
}
