//! A thread that only works for others stands where Windows puts it: under the engine's workers, which spin while they wait. As long as nobody needs what
//! it does at once, that is right. Whoever stands still for it lends it a rank above theirs until he goes on ([`Ranks::lend`]).
//!
//! Ported from `TrustNo1/Darner` `75e27bf5` (GPL-3.0-or-later).
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenThread, SetThreadPriority, THREAD_PRIORITY, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL,
    THREAD_PRIORITY_TIME_CRITICAL, THREAD_SET_LIMITED_INFORMATION,
};

/// The rank of a thread that goes before the engine's. (Where there are few processors the driver's own threads need one too, and the engine's stand lower.)
pub(super) fn above_the_rest() -> THREAD_PRIORITY {
    static RANK: OnceLock<THREAD_PRIORITY> = OnceLock::new();
    *RANK.get_or_init(|| {
        if std::thread::available_parallelism().map_or(1, |n| n.get()) > 12 {
            THREAD_PRIORITY_TIME_CRITICAL
        } else {
            THREAD_PRIORITY_HIGHEST
        }
    })
}

/// Threads that work for whoever stands still.
#[derive(Default)]
pub(super) struct Ranks(Mutex<All>);

#[derive(Default)]
struct All {
    /// Their handles, which are never closed: they work until the process ends.
    threads: Vec<usize>,
    /// How many stand still.
    waiting: u32,
}

impl All {
    fn stand(&self, rank: THREAD_PRIORITY) {
        for &thread in &self.threads {
            // SAFETY: a thread of ours, by a handle that stays. (Where it may not be lifted it goes on as it is.)
            let _ = unsafe { SetThreadPriority(HANDLE(thread as *mut _), rank) };
        }
    }
}

impl Ranks {
    fn all(&self) -> MutexGuard<'_, All> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The calling thread is one of them from now on.
    pub(super) fn join(&self) {
        // SAFETY: the calling thread's own number.
        let Ok(me) = (unsafe { OpenThread(THREAD_SET_LIMITED_INFORMATION, false, GetCurrentThreadId()) }) else { return };
        let mut all = self.all();
        all.threads.push(me.0 as usize);
        if all.waiting > 0 {
            all.stand(above_the_rest());
        }
    }

    /// Somebody begins to stand still for them, until what this returns is gone.
    pub(super) fn lend(&self) -> Lent<'_> {
        let mut all = self.all();
        all.waiting += 1;
        if all.waiting == 1 {
            all.stand(above_the_rest());
        }
        Lent(self)
    }
}

pub(super) struct Lent<'a>(&'a Ranks);

impl Drop for Lent<'_> {
    fn drop(&mut self) {
        let mut all = self.0.all();
        all.waiting -= 1;
        if all.waiting == 0 {
            all.stand(THREAD_PRIORITY_NORMAL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::*};
    use windows::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};

    #[test]
    fn lending_lifts_joined_threads_and_restores_on_last_drop() {
        let ranks = Ranks::default();
        let ready = AtomicBool::new(false);
        let check = AtomicBool::new(false);
        let stop = AtomicBool::new(false);
        let during = AtomicI32::new(i32::MIN);
        let after = AtomicI32::new(i32::MIN);

        // SAFETY: querying the calling thread's own priority.
        let rank = || unsafe { GetThreadPriority(GetCurrentThread()) };

        std::thread::scope(|s| {
            s.spawn(|| {
                ranks.join();
                ready.store(true, Release);
                while !check.load(Acquire) {
                    std::thread::yield_now();
                }
                during.store(rank(), Release);
                while !stop.load(Acquire) {
                    std::thread::yield_now();
                }
                after.store(rank(), Release);
            });

            while !ready.load(Acquire) {
                std::thread::yield_now();
            }
            let first = ranks.lend();
            let second = ranks.lend();
            check.store(true, Release);
            while during.load(Acquire) == i32::MIN {
                std::thread::yield_now();
            }
            drop(first);
            // Still one waiter active; dropping the second restores NORMAL.
            assert_eq!(ranks.all().waiting, 1);
            drop(second);
            assert_eq!(ranks.all().waiting, 0);
            stop.store(true, Release);
        });

        assert_eq!(during.load(Acquire), above_the_rest().0);
        assert_eq!(after.load(Acquire), THREAD_PRIORITY_NORMAL.0);
    }
}
