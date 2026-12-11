//! Respawn decisions as a pure state machine, separated from the signal
//! loop so the policy is testable without spawning or signals: a service
//! exited at some instant; given the policy and its recent history, the
//! decision is "respawn after D ms" or "give up". The imperative shell in
//! [`crate::init`] feeds it monotonic milliseconds and obeys.

use crate::config::Respawn;

/// An exit within this many ms of the start counts as a "quick exit" — a
/// service that cannot even come up. 1 s: a real service (node, gateway)
/// takes longer than that to do anything useful, so anything faster is a
/// crash loop, not work.
pub const QUICK_EXIT_MS: u64 = 1_000;

/// After this many *consecutive* quick exits the supervisor backs off.
/// 5: enough restarts to ride out a transient (a dependency mounting, a
/// link coming up) without flooding the console for a broken binary.
pub const QUICK_EXIT_LIMIT: u32 = 5;

/// The back-off respawn interval, ms, once [`QUICK_EXIT_LIMIT`] is hit.
/// 30 s: long enough to stop the log flood, short enough that a service
/// whose dependency appears later still comes back unattended.
pub const BACKOFF_MS: u64 = 30_000;

/// The respawn policy, from the config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// Respawn at all?
    pub respawn: Respawn,
    /// The normal delay before a respawn, ms (`respawn_delay_ms`).
    pub delay_ms: u64,
}

/// Per-service supervision history: the consecutive-quick-exit streak.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ServiceState {
    quick_exits: u32,
}

/// What the supervisor does about one exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Start the service again this many ms after the exit.
    RespawnAfterMs(u64),
    /// Leave it down (`respawn=never`).
    GiveUp,
}

impl ServiceState {
    /// The service started at `started_at_ms` and exited at
    /// `exited_at_ms` (any monotonic ms clock). Updates the streak and
    /// decides. A run of at least [`QUICK_EXIT_MS`] resets the streak; a
    /// streak of [`QUICK_EXIT_LIMIT`] stretches the delay to
    /// [`BACKOFF_MS`].
    pub fn on_exit(&mut self, started_at_ms: u64, exited_at_ms: u64, policy: &Policy) -> Decision {
        if policy.respawn == Respawn::Never {
            return Decision::GiveUp;
        }
        if exited_at_ms.saturating_sub(started_at_ms) < QUICK_EXIT_MS {
            self.quick_exits += 1;
        } else {
            self.quick_exits = 0;
        }
        if self.quick_exits >= QUICK_EXIT_LIMIT {
            Decision::RespawnAfterMs(BACKOFF_MS)
        } else {
            Decision::RespawnAfterMs(policy.delay_ms)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALWAYS: Policy = Policy {
        respawn: Respawn::Always,
        delay_ms: 100,
    };

    #[test]
    fn never_gives_up_immediately_without_touching_the_streak() {
        let never = Policy {
            respawn: Respawn::Never,
            delay_ms: 100,
        };
        let mut s = ServiceState::default();
        assert_eq!(s.on_exit(0, 0, &never), Decision::GiveUp);
        assert_eq!(s, ServiceState::default());
    }

    #[test]
    fn a_long_run_respawns_after_the_configured_delay() {
        let mut s = ServiceState::default();
        assert_eq!(s.on_exit(0, 5_000, &ALWAYS), Decision::RespawnAfterMs(100));
    }

    #[test]
    fn exactly_the_threshold_is_not_a_quick_exit() {
        let mut s = ServiceState::default();
        // "within 1 s" is strict: a run of exactly QUICK_EXIT_MS resets.
        assert_eq!(
            s.on_exit(0, QUICK_EXIT_MS, &ALWAYS),
            Decision::RespawnAfterMs(100)
        );
        assert_eq!(s.quick_exits, 0);
    }

    #[test]
    fn five_quick_exits_in_a_row_back_off_to_30s() {
        let mut s = ServiceState::default();
        let mut t = 0;
        for i in 1..QUICK_EXIT_LIMIT {
            assert_eq!(
                s.on_exit(t, t + 10, &ALWAYS),
                Decision::RespawnAfterMs(100),
                "exit {i} still uses the normal delay"
            );
            t += 1_000;
        }
        assert_eq!(
            s.on_exit(t, t + 10, &ALWAYS),
            Decision::RespawnAfterMs(BACKOFF_MS),
            "the {QUICK_EXIT_LIMIT}th quick exit backs off"
        );
        // And it stays backed off while the crashes stay quick.
        assert_eq!(
            s.on_exit(t + 1_000, t + 1_010, &ALWAYS),
            Decision::RespawnAfterMs(BACKOFF_MS)
        );
    }

    #[test]
    fn one_good_run_resets_the_streak() {
        let mut s = ServiceState::default();
        for _ in 0..QUICK_EXIT_LIMIT {
            let _ = s.on_exit(0, 10, &ALWAYS);
        }
        assert_eq!(
            s.on_exit(0, 10, &ALWAYS),
            Decision::RespawnAfterMs(BACKOFF_MS)
        );
        // A run of 2 s: back to the normal delay, streak cleared.
        assert_eq!(s.on_exit(0, 2_000, &ALWAYS), Decision::RespawnAfterMs(100));
        assert_eq!(s.on_exit(0, 10, &ALWAYS), Decision::RespawnAfterMs(100));
    }
}
