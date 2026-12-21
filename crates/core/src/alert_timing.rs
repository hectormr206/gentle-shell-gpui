//! When an alert may play: the context-high episode latch and the repeat
//! gate, mirroring Gentle Shell's notification timing. Pure: callers pass the
//! clock reading; playing and the shared state are the app's (`alerts`).

use std::time::{Duration, Instant};

use crate::notifications::Alert;

/// `NOTIFICATION_TTL_MS`: an occurrence older than this never plays.
const TTL: Duration = Duration::from_millis(2000);

/// How long a session must stay idle before "finished" is told (desktop alert
/// and phone notification). A turn that ends and starts again within it (a
/// background agent's result waking the agent) never finished.
pub const FINISHED_GRACE: Duration = Duration::from_secs(10);

/// What keeps a turn's end from being told.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Busy {
    /// The main agent runs.
    pub running: bool,
    /// Background agents or jobs of the tab run.
    pub background: bool,
    /// The connection to the session is being restored: what runs is unknown
    /// until its snapshot.
    pub reconnecting: bool,
}

/// A turn-ended alert waiting out [`FINISHED_GRACE`]. Pure: callers pass the
/// clock reading. The completion stays pending while the main agent runs,
/// background agents or jobs run, or the connection is being restored; the
/// grace starts again when none of them is left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TurnEndHold {
    /// A turn ended and its alert has not been told or dropped.
    pending: bool,
    /// When the pending alert is due; none while something blocks it.
    due: Option<Instant>,
}

impl TurnEndHold {
    /// The turn settled at `now`: its alert is due after the grace.
    pub fn settled(&mut self, now: Instant) {
        self.pending = true;
        self.due = Some(now + FINISHED_GRACE);
    }

    /// The agent runs again, or the conversation or backend is gone: nothing
    /// ended.
    pub fn cancel(&mut self) {
        *self = Self::default();
    }

    /// Whether an alert is waiting, so [`TurnEndHold::observe`] is worth
    /// calling.
    pub fn pending(&self) -> bool {
        self.pending
    }

    /// What runs now, seen at any time while an alert is pending. The main
    /// agent running drops it; background work or a reconnection blocks it;
    /// once nothing blocks a blocked one, the grace starts again: `true` then,
    /// and the caller waits for it.
    pub fn observe(&mut self, now: Instant, busy: Busy) -> bool {
        if !self.pending {
            return false;
        }
        if busy.running {
            self.cancel();
        } else if busy.background || busy.reconnecting {
            self.due = None;
        } else if self.due.is_none() {
            self.due = Some(now + FINISHED_GRACE);
            return true;
        }
        false
    }

    /// `true` exactly once, when the grace has ended and nothing blocks.
    pub fn release(&mut self, now: Instant, busy: Busy) -> bool {
        if self.due.is_none_or(|due| now < due) {
            return false;
        }
        self.observe(now, busy);
        let told = self.pending && self.due.is_some();
        if told {
            self.cancel();
        }
        told
    }
}

/// `ContextHighLatch`: one alert per high episode. A finite reading below the
/// threshold rearms it; an unknown reading (`None`, right after a compaction)
/// keeps it. Call [`ContextLatch::rearm`] after a successful compaction or a
/// session switch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ContextLatch {
    high: bool,
}

impl ContextLatch {
    /// `true` exactly once while `percent` stays at or above `threshold`.
    pub fn observe(&mut self, percent: Option<f64>, threshold: f64) -> bool {
        let Some(percent) = percent.filter(|p| p.is_finite()) else {
            return false;
        };
        if percent < threshold {
            self.high = false;
            return false;
        }
        !std::mem::replace(&mut self.high, true)
    }

    pub fn rearm(&mut self) {
        self.high = false;
    }
}

/// Drops repeats: the same alert within the occurrence TTL, and anything not
/// louder than the last played alert within `minimumIntervalMs`.
#[derive(Debug, Default)]
pub struct Gate {
    last: Option<(Alert, Instant)>,
}

impl Gate {
    /// An empty gate, usable in a `static`.
    pub const fn new() -> Self {
        Gate { last: None }
    }

    pub fn admit(&mut self, alert: Alert, now: Instant, minimum_interval: Duration) -> bool {
        if let Some((last, at)) = self.last {
            let since = now.saturating_duration_since(at);
            if (last == alert && since < TTL)
                || (since < minimum_interval && alert.priority() <= last.priority())
            {
                return false;
            }
        }
        self.last = Some((alert, now));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_drops_repeats_and_quieter_alerts() {
        let mut gate = Gate::default();
        let t = Instant::now();
        let interval = Duration::from_millis(1000);
        assert!(gate.admit(Alert::TurnEnded, t, interval));
        // Same alert inside the 2 s TTL.
        assert!(!gate.admit(Alert::TurnEnded, t + Duration::from_millis(1500), interval));
        // Louder alert inside the minimum interval still plays.
        assert!(gate.admit(Alert::NeedsYou, t + Duration::from_millis(1600), interval));
        // Quieter or equal priority inside the interval does not.
        assert!(!gate.admit(Alert::TurnEnded, t + Duration::from_millis(2000), interval));
        assert!(!gate.admit(
            Alert::ContextHigh,
            t + Duration::from_millis(2100),
            interval
        ));
        // After both windows anything plays again.
        assert!(gate.admit(Alert::TurnEnded, t + Duration::from_millis(3700), interval));
        assert!(gate.admit(
            Alert::NeedsYou,
            t + Duration::from_millis(5800),
            Duration::ZERO
        ));
    }

    const SEC: Duration = Duration::from_secs(1);
    const FREE: Busy = Busy {
        running: false,
        background: false,
        reconnecting: false,
    };
    const BACKGROUND: Busy = Busy {
        background: true,
        ..FREE
    };

    #[test]
    fn a_turn_end_is_told_only_if_the_session_stays_idle_for_the_grace() {
        let t = Instant::now();
        let end = t + FINISHED_GRACE;
        // Working again within the window: no alert, ever.
        let mut hold = TurnEndHold::default();
        hold.settled(t);
        hold.cancel();
        assert!(!hold.release(end, FREE));
        // Still idle when the window ends: one alert, after the window.
        hold.settled(t);
        assert!(!hold.release(end - Duration::from_millis(1), FREE));
        assert!(hold.release(end, FREE));
        assert!(!hold.release(end + SEC, FREE));
        // A timer of an earlier settle never releases a later one early.
        hold.settled(t);
        hold.cancel();
        hold.settled(t + 5 * SEC);
        assert!(!hold.release(end, FREE));
        assert!(hold.release(end + 5 * SEC, FREE));
    }

    #[test]
    fn a_running_agent_cancels_and_an_idle_one_is_not_told_twice() {
        let t = Instant::now();
        let end = t + FINISHED_GRACE;
        let running = Busy {
            running: true,
            ..FREE
        };
        let mut hold = TurnEndHold::default();
        hold.settled(t);
        assert!(!hold.release(end, running));
        assert!(!hold.pending());
        assert!(!hold.release(end + FINISHED_GRACE, FREE));
        // Seen running during the window (a snapshot): cancelled there.
        hold.settled(t);
        assert!(!hold.observe(t + SEC, running));
        assert!(!hold.release(end, FREE));
    }

    #[test]
    fn background_work_keeps_the_completion_pending_and_restarts_the_grace() {
        let t = Instant::now();
        // It ends before the first deadline: nothing at t+10, one at t+19.5.
        let mut hold = TurnEndHold::default();
        hold.settled(t);
        assert!(!hold.observe(t, BACKGROUND));
        let ended = t + Duration::from_millis(9500);
        assert!(hold.observe(ended, FREE));
        assert!(!hold.release(t + FINISHED_GRACE, FREE));
        assert!(!hold.release(ended + FINISHED_GRACE - Duration::from_millis(1), FREE));
        assert!(hold.release(ended + FINISHED_GRACE, FREE));
        assert!(!hold.release(ended + 2 * FINISHED_GRACE, FREE));
        // It ends after the first deadline: the release finds it still
        // running, and the grace starts when it ends.
        hold.settled(t);
        assert!(!hold.release(t + FINISHED_GRACE, BACKGROUND));
        assert!(hold.pending());
        assert!(!hold.observe(t + 30 * SEC, BACKGROUND));
        assert!(hold.observe(t + 60 * SEC, FREE));
        assert!(!hold.observe(t + 61 * SEC, FREE));
        assert!(hold.release(t + 60 * SEC + FINISHED_GRACE, FREE));
        // Seen running at the first deadline, then a new turn in the new
        // grace: nothing is told.
        hold.settled(t);
        hold.observe(t, BACKGROUND);
        assert!(hold.observe(t + 5 * SEC, FREE));
        hold.cancel();
        assert!(!hold.release(t + 5 * SEC + FINISHED_GRACE, FREE));
        // Background work ending with nothing pending tells nothing.
        assert!(!TurnEndHold::default().observe(t, FREE));
    }

    #[test]
    fn a_backend_exit_or_reconnection_never_tells_a_stale_end() {
        let t = Instant::now();
        let end = t + FINISHED_GRACE;
        let reconnecting = Busy {
            reconnecting: true,
            ..FREE
        };
        // An exit cancels, a blocked completion included: it cannot re-arm.
        let mut hold = TurnEndHold::default();
        hold.settled(t);
        hold.observe(t, BACKGROUND);
        hold.cancel();
        assert!(!hold.observe(end, FREE));
        assert!(!hold.release(end + FINISHED_GRACE, FREE));
        // While reconnecting nothing is told, even past the deadline.
        hold.settled(t);
        assert!(!hold.release(end, reconnecting));
        assert!(!hold.release(end + 100 * SEC, reconnecting));
        // The snapshot says idle: a fresh grace, then one alert.
        let seen = end + 100 * SEC;
        assert!(hold.observe(seen, FREE));
        assert!(!hold.release(seen + FINISHED_GRACE - Duration::from_millis(1), FREE));
        assert!(hold.release(seen + FINISHED_GRACE, FREE));
        // The snapshot says running, or background work: none now, none ever
        // for the running one.
        hold.settled(t);
        hold.observe(t + SEC, reconnecting);
        hold.observe(
            seen,
            Busy {
                running: true,
                ..FREE
            },
        );
        assert!(!hold.observe(seen + SEC, FREE));
        assert!(!hold.release(seen + 2 * FINISHED_GRACE, FREE));
        hold.settled(t);
        hold.observe(t + SEC, reconnecting);
        assert!(!hold.observe(seen, BACKGROUND));
        assert!(hold.pending());
    }

    #[test]
    fn context_latch_fires_once_per_episode() {
        let mut latch = ContextLatch::default();
        assert!(!latch.observe(Some(89.9), 90.));
        assert!(latch.observe(Some(90.), 90.));
        assert!(!latch.observe(Some(95.), 90.));
        // Unknown readings (after a compaction) keep the episode.
        assert!(!latch.observe(None, 90.));
        assert!(!latch.observe(Some(f64::NAN), 90.));
        assert!(!latch.observe(Some(96.), 90.));
        assert!(!latch.observe(Some(40.), 90.));
        assert!(latch.observe(Some(91.), 90.));
        latch.rearm();
        assert!(latch.observe(Some(91.), 90.));
    }
}
