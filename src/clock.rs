//! Milliseconds, microseconds and waiting, from the caller's runtime
//! (always built, `no_std`).
//!
//! [`Clock`] is the one time seam of the workspace: a shared, read-only view
//! of monotonic time (`&self`), so one clock can be shared by reference,
//! cloned and used across tasks. Virtual or test clocks that mutate their
//! state use interior mutability (`Cell`, `Rc<Cell>`, atomics).
//!
//! `zenoh_lite::Clock` and `smbus::Clock` re-export this trait.

/// Monotonic time and waiting, from the caller's runtime.
pub trait Clock {
    /// Milliseconds since an arbitrary, fixed start; never decreases.
    fn now_ms(&self) -> u64;

    /// Completes at or after `deadline_ms`. Must be cancel safe.
    async fn sleep_until_ms(&self, deadline_ms: u64);

    /// Microseconds since the same start.
    ///
    /// Default: `now_ms() * 1000` (1 ms resolution, saturating on overflow);
    /// boards and hosts with a finer timer override it.
    fn now_us(&self) -> u64 {
        self.now_ms().saturating_mul(1000)
    }

    /// Waits at least `us` microseconds. Must be cancel safe.
    ///
    /// Default: [`Clock::sleep_until_ms`] to `now_ms() + ceil(us / 1000)`
    /// (saturating); override for sub-millisecond waits.
    async fn delay_us(&self, us: u32) {
        let ms = u64::from(us).div_ceil(1000);
        self.sleep_until_ms(self.now_ms().saturating_add(ms)).await;
    }
}

impl<C: Clock + ?Sized> Clock for &C {
    fn now_ms(&self) -> u64 {
        (**self).now_ms()
    }

    async fn sleep_until_ms(&self, deadline_ms: u64) {
        (**self).sleep_until_ms(deadline_ms).await;
    }

    fn now_us(&self) -> u64 {
        (**self).now_us()
    }

    async fn delay_us(&self, us: u32) {
        (**self).delay_us(us).await;
    }
}

#[cfg(test)]
mod tests {
    use core::cell::Cell;

    use super::Clock;

    /// A virtual clock using only the required methods, so `now_us` and
    /// `delay_us` exercise the trait defaults.
    struct CoarseClock {
        now_ms: Cell<u64>,
        last_deadline: Cell<Option<u64>>,
    }

    impl CoarseClock {
        fn new(start_ms: u64) -> Self {
            Self {
                now_ms: Cell::new(start_ms),
                last_deadline: Cell::new(None),
            }
        }
    }

    impl Clock for CoarseClock {
        fn now_ms(&self) -> u64 {
            self.now_ms.get()
        }

        async fn sleep_until_ms(&self, deadline_ms: u64) {
            self.last_deadline.set(Some(deadline_ms));
            self.now_ms.set(self.now_ms.get().max(deadline_ms));
        }
    }

    /// A virtual clock that overrides all four methods, to prove `&C`
    /// forwards overrides rather than falling back to defaults.
    struct FineClock {
        now_us: Cell<u64>,
        last_delay_us: Cell<Option<u32>>,
        last_deadline_ms: Cell<Option<u64>>,
    }

    impl FineClock {
        fn new(start_us: u64) -> Self {
            Self {
                now_us: Cell::new(start_us),
                last_delay_us: Cell::new(None),
                last_deadline_ms: Cell::new(None),
            }
        }
    }

    impl Clock for FineClock {
        fn now_ms(&self) -> u64 {
            self.now_us.get() / 1000
        }

        async fn sleep_until_ms(&self, deadline_ms: u64) {
            self.last_deadline_ms.set(Some(deadline_ms));
            let target_us = deadline_ms.saturating_mul(1000);
            self.now_us.set(self.now_us.get().max(target_us));
        }

        fn now_us(&self) -> u64 {
            self.now_us.get()
        }

        async fn delay_us(&self, us: u32) {
            self.last_delay_us.set(Some(us));
            self.now_us
                .set(self.now_us.get().saturating_add(u64::from(us)));
        }
    }

    #[test]
    fn default_now_us_scales_and_saturates() {
        let c = CoarseClock::new(42);
        assert_eq!(c.now_us(), 42_000);
        c.now_ms.set(u64::MAX);
        assert_eq!(c.now_us(), u64::MAX);
    }

    #[test]
    fn default_delay_us_rounds_up_to_ms_and_saturates() {
        let c = CoarseClock::new(10);
        futures::executor::block_on(c.delay_us(0));
        assert_eq!(c.last_deadline.get(), Some(10));
        assert_eq!(c.now_ms(), 10);

        futures::executor::block_on(c.delay_us(1));
        assert_eq!(c.last_deadline.get(), Some(11));
        assert_eq!(c.now_ms(), 11);

        futures::executor::block_on(c.delay_us(999));
        assert_eq!(c.last_deadline.get(), Some(12));
        assert_eq!(c.now_ms(), 12);

        futures::executor::block_on(c.delay_us(1000));
        assert_eq!(c.last_deadline.get(), Some(13));
        assert_eq!(c.now_ms(), 13);

        futures::executor::block_on(c.delay_us(1001));
        assert_eq!(c.last_deadline.get(), Some(15));
        assert_eq!(c.now_ms(), 15);

        c.now_ms.set(u64::MAX - 1);
        futures::executor::block_on(c.delay_us(u32::MAX));
        assert_eq!(c.last_deadline.get(), Some(u64::MAX));
        assert_eq!(c.now_ms(), u64::MAX);
    }

    #[test]
    fn ref_impl_forwards_all_four_methods() {
        fn check<C: Clock>(c: C) -> (u64, u64) {
            futures::executor::block_on(c.delay_us(250));
            let after_delay = c.now_us();
            futures::executor::block_on(c.sleep_until_ms(5));
            (after_delay, c.now_ms())
        }

        let fine = FineClock::new(1_500);
        let r: &FineClock = &fine;
        assert_eq!(check(r), (1_750, 5));
        assert_eq!(fine.last_delay_us.get(), Some(250));
        assert_eq!(fine.last_deadline_ms.get(), Some(5));
        assert_eq!(r.now_us(), 5_000);
    }

    #[cfg(feature = "zenoh-lite")]
    #[test]
    fn zenoh_lite_clock_is_the_shared_trait() {
        struct LiteOnly(Cell<u64>);

        impl crate::zenoh_lite::Clock for LiteOnly {
            fn now_ms(&self) -> u64 {
                self.0.get()
            }
            async fn sleep_until_ms(&self, deadline_ms: u64) {
                self.0.set(self.0.get().max(deadline_ms));
            }
        }

        fn needs_clock<C: Clock>(c: C) -> u64 {
            c.now_ms()
        }

        assert_eq!(needs_clock(LiteOnly(Cell::new(7))), 7);
    }

    #[cfg(feature = "smbus")]
    #[test]
    fn smbus_clock_is_the_shared_trait() {
        struct SmbusOnly(Cell<u64>);

        impl crate::smbus::Clock for SmbusOnly {
            fn now_ms(&self) -> u64 {
                self.0.get()
            }
            async fn sleep_until_ms(&self, deadline_ms: u64) {
                self.0.set(self.0.get().max(deadline_ms));
            }
        }

        fn needs_clock<C: Clock>(c: C) -> u64 {
            c.now_ms()
        }

        assert_eq!(needs_clock(SmbusOnly(Cell::new(9))), 9);
    }
}
