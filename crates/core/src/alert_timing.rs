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

/// A turn-ended alert waiting out [`FINISHED_GRACE`]. Pure: callers pass the
/// clock reading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TurnEndHold {
    due: Option<Instant>,
}

impl TurnEndHold {
    /// The turn settled at `now`: its alert is due after the grace.
    pub fn settled(&mut self, now: Instant) {
        self.due = Some(now + FINISHED_GRACE);
    }

    /// The agent started working again: the turn did not end.
    pub fn started(&mut self) {
        self.due = None;
    }

    /// `true` exactly once, when the grace has ended and the session is still
    /// idle. Background agents or jobs still running drop the alert.
    pub fn release(&mut self, now: Instant, background_running: bool) -> bool {
        if self.due.is_none_or(|due| now < due) {
            return false;
        }
        self.due = None;
        !background_running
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

    #[test]
    fn a_turn_end_is_told_only_if_the_session_stays_idle_for_the_grace() {
        let t = Instant::now();
        let end = t + FINISHED_GRACE;
        // Working again within the window: no alert, ever.
        let mut hold = TurnEndHold::default();
        hold.settled(t);
        hold.started();
        assert!(!hold.release(end, false));
        // Still idle when the window ends: one alert, after the window.
        hold.settled(t);
        assert!(!hold.release(end - Duration::from_millis(1), false));
        assert!(hold.release(end, false));
        assert!(!hold.release(end + Duration::from_secs(1), false));
        // A background agent or job still running: no alert.
        hold.settled(t);
        assert!(!hold.release(end, true));
        assert!(!hold.release(end + Duration::from_secs(1), false));
        // A timer of an earlier settle never releases a later one early.
        hold.settled(t);
        hold.started();
        hold.settled(t + Duration::from_secs(5));
        assert!(!hold.release(end, false));
        assert!(hold.release(end + Duration::from_secs(5), false));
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
