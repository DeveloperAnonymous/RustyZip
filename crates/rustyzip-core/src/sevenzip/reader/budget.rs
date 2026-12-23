use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::error::Result;

const CHECK_INTERVAL: Duration = Duration::from_millis(20);

/// An amount that threads share, such as bytes of memory. Who asks for more than there is at
/// all gets it once nobody else has any.
pub(super) struct Budget {
    limit: u64,
    used: Mutex<u64>,
    freed: Condvar,
}

impl Budget {
    pub fn new(limit: u64) -> Self {
        Self { limit, used: Mutex::new(0), freed: Condvar::new() }
    }

    pub fn try_reserve(&self, amount: u64) -> Option<Share<'_>> {
        self.take(&mut self.lock(), amount)
    }

    /// Waits until `amount` is free, or until `check` fails.
    pub fn reserve(&self, amount: u64, check: impl Fn() -> Result<()>) -> Result<Share<'_>> {
        let mut used = self.lock();

        loop {
            check()?;

            if let Some(share) = self.take(&mut used, amount) {
                return Ok(share);
            }

            used = self.freed.wait_timeout(used, CHECK_INTERVAL).expect("budget lock poisoned").0;
        }
    }

    fn lock(&self) -> MutexGuard<'_, u64> {
        self.used.lock().expect("budget lock poisoned")
    }

    fn take(&self, used: &mut u64, amount: u64) -> Option<Share<'_>> {
        let fits = *used == 0 || used.saturating_add(amount) <= self.limit;
        if !fits {
            return None;
        }

        *used += amount;

        Some(Share { budget: self, amount })
    }
}

/// A part of a [`Budget`], given back when it is dropped.
pub(super) struct Share<'b> {
    budget: &'b Budget,
    amount: u64,
}

impl Share<'_> {
    /// Makes a share of its own out of a part of this one.
    pub fn split(&mut self, amount: u64) -> Self {
        self.amount -= amount;

        Self { budget: self.budget, amount }
    }
}

impl Drop for Share<'_> {
    fn drop(&mut self) {
        *self.budget.lock() -= self.amount;
        self.budget.freed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    use super::*;
    use crate::error::Error;

    #[test]
    fn shares_never_exceed_the_limit() {
        const LIMIT: u64 = 100;
        let budget = Budget::new(LIMIT);
        let taken = AtomicU64::new(0);

        thread::scope(|scope| {
            for amount in [30, 40, 50, 60, 70] {
                let (budget, taken) = (&budget, &taken);
                scope.spawn(move || {
                    for _ in 0..200 {
                        let share = budget.reserve(amount, || Ok(())).unwrap();
                        assert!(taken.fetch_add(amount, Ordering::SeqCst) + amount <= LIMIT);
                        taken.fetch_sub(amount, Ordering::SeqCst);
                        drop(share);
                    }
                });
            }
        });

        assert_eq!(*budget.lock(), 0);
    }

    #[test]
    fn more_than_the_limit_is_given_to_one_at_a_time() {
        let budget = Budget::new(100);
        let share = budget.try_reserve(500).unwrap();
        assert!(budget.try_reserve(1).is_none());

        drop(share);
        assert!(budget.try_reserve(1).is_some());
    }

    #[test]
    fn a_failed_check_ends_the_wait() {
        let budget = Budget::new(100);
        let _all = budget.try_reserve(100).unwrap();
        let result = budget.reserve(1, || Err(Error::Cancelled));

        assert!(matches!(result, Err(Error::Cancelled)));
    }
}
