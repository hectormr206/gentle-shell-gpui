//! When an alert may play: the context-high episode latch and the repeat
//! gate, mirroring Gentle Shell's notification timing. Pure: callers pass the
//! clock reading; playing and the shared state are the app's (`alerts`).

use std::time::{Duration, Instant};

use crate::notifications::Alert;
use crate::remote_machines::Activity;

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
/// clock reading. The completion stays pending while background agents or jobs
/// run or the connection is being restored; the grace starts again when
/// neither is left.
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

/// What another machine's list says of the session a tab follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listing {
    /// The machine isn't connected, or its list isn't in since it connected.
    Offline,
    /// Not listed, closed or asleep: there is no turn to tell of.
    Gone,
    /// Listed as doing `activity`; `generation` is new each time that changes
    /// (none from an older server).
    Session {
        activity: Activity,
        generation: Option<u64>,
    },
    /// Listed idle since its server started again: what ran then was
    /// interrupted, and it hasn't run since.
    Restored { generation: Option<u64> },
}

/// A turn-ended alert of another machine's session, from what its server
/// lists: it went from working to idle and stayed there [`FINISHED_GRACE`].
#[derive(Clone, Copy, Debug, Default)]
pub struct RemoteTurnEnd {
    /// The server has listed what the session does.
    reports: bool,
    /// What it was last listed as, and the list's number for it.
    last: Option<(Activity, Option<u64>)>,
    /// The connection dropped since then.
    offline: bool,
    /// A turn's end is waiting to be told, or a turn ran when the connection
    /// dropped.
    pending: bool,
    due: Option<Instant>,
    /// The person stopped a turn whose end isn't listed yet: that end isn't
    /// told.
    aborted: bool,
    /// A turn started whose end isn't listed yet.
    unlisted: bool,
}

impl RemoteTurnEnd {
    /// Whether the server lists what the session does, so this tells of its
    /// turns.
    pub fn reports(&self) -> bool {
        self.reports
    }

    pub fn pending(&self) -> bool {
        self.pending
    }

    /// The turn was stopped by the person. Its end may be listed already, or
    /// only after.
    pub fn abort(&mut self) {
        // An end already waiting is the stopped turn's, unless a turn started
        // after it: then, as with none waiting, the stopped turn's end is
        // still to be listed, maybe not even its start.
        self.aborted = !self.pending || self.unlisted;
        self.pending = false;
        self.due = None;
    }

    /// A turn started: a stop heard before it silenced an earlier one.
    pub fn started(&mut self) {
        self.unlisted = true;
        self.aborted = false;
    }

    /// A turn ended on its own, so a stop heard before it was an earlier one.
    pub fn settled(&mut self) {
        self.aborted = false;
    }

    /// The tab's conversation was replaced: what waited to be told of the
    /// other one is dropped. What the session was last listed as stays.
    pub fn replaced(&mut self) {
        self.pending = false;
        self.due = None;
        self.aborted = false;
    }

    /// What the list says at `now`. `true` when a grace started: the caller
    /// waits for it and asks [`RemoteTurnEnd::release`].
    pub fn observe(&mut self, listing: Listing, now: Instant) -> bool {
        let (activity, generation) = match listing {
            Listing::Offline => {
                self.offline = true;
                self.pending |= matches!(self.last, Some((Activity::Working, _)));
                self.due = None;
                return false;
            }
            Listing::Gone => {
                *self = Self {
                    reports: self.reports,
                    ..Self::default()
                };
                return false;
            }
            Listing::Session {
                activity,
                generation,
            } => (activity, generation),
            Listing::Restored { generation } => {
                // A fresh start: nothing waits, and only its number is kept,
                // for a turn that runs while nobody is looking.
                *self = Self {
                    reports: true,
                    last: Some((Activity::Idle, generation)),
                    ..Self::default()
                };
                return false;
            }
        };
        self.reports = true;
        let was = self.last.replace((activity, generation));
        let offline = std::mem::take(&mut self.offline);
        if activity != Activity::Idle {
            // A turn that ended in an error has no idle end to come.
            self.aborted &= activity != Activity::Error;
            self.pending = false;
            self.due = None;
            return false;
        }
        let Some((was, before)) = was else {
            return false;
        };
        // A new number for an idle session: it did something in between.
        let changed = generation
            .zip(before)
            .is_some_and(|(now, then)| now != then);
        // The first end listed after a stop is the stopped turn's.
        if self.aborted && (was != Activity::Idle || changed) {
            self.aborted = false;
            self.pending = false;
            self.due = None;
            return false;
        }
        let ended = was == Activity::Working
            || offline && self.pending
            || changed && (offline || was == Activity::Idle);
        if ended {
            self.unlisted = false;
            self.pending = true;
            self.due = Some(now + FINISHED_GRACE);
        }
        ended
    }

    /// `true` exactly once, when the grace of an end has passed.
    pub fn release(&mut self, now: Instant) -> bool {
        if self.due.is_none_or(|due| now < due) {
            return false;
        }
        self.due = None;
        self.pending = false;
        true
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

    fn listed(activity: Activity, generation: u64) -> Listing {
        Listing::Session {
            activity,
            generation: Some(generation),
        }
    }

    fn old(activity: Activity) -> Listing {
        Listing::Session {
            activity,
            generation: None,
        }
    }

    /// How many alerts a run of listings tells: each step is seen at its
    /// second, and every grace that ran out before the next one is asked.
    fn told(hold: &mut RemoteTurnEnd, steps: &[(u64, Listing)]) -> Vec<u64> {
        let t = Instant::now();
        let mut told = Vec::new();
        let mut steps = steps.iter().peekable();
        for second in 0..200 {
            if let Some((_, listing)) = steps.next_if(|(at, _)| *at == second) {
                hold.observe(*listing, t + SEC * second as u32);
            }
            if hold.release(t + SEC * second as u32) {
                told.push(second);
            }
        }
        told
    }

    fn run(steps: &[(u64, Listing)]) -> Vec<u64> {
        told(&mut RemoteTurnEnd::default(), steps)
    }

    use Activity::{Error, Idle, Waiting, Working};

    #[test]
    fn a_listed_turn_end_is_told_after_the_grace() {
        assert_eq!(run(&[(0, listed(Working, 1)), (5, listed(Idle, 2))]), [15]);
        // Said again, it is still one end.
        assert_eq!(
            run(&[
                (0, listed(Working, 1)),
                (5, listed(Idle, 2)),
                (9, listed(Idle, 2))
            ]),
            [15]
        );
        // An older server lists no generation.
        assert_eq!(run(&[(0, old(Working)), (5, old(Idle))]), [15]);
        // Idle the first time it is seen: nothing ended.
        assert_eq!(run(&[(0, listed(Idle, 2))]), [0u64; 0]);
    }

    #[test]
    fn anything_but_idle_within_the_grace_cancels_it() {
        for next in [
            listed(Working, 3),
            listed(Waiting, 3),
            listed(Error, 3),
            Listing::Gone,
        ] {
            assert_eq!(
                run(&[(0, listed(Working, 1)), (5, listed(Idle, 2)), (9, next)]),
                [0u64; 0],
                "{next:?}"
            );
        }
        // Idle after a question or an error is not a turn's end.
        assert_eq!(
            run(&[(0, listed(Waiting, 1)), (5, listed(Idle, 2))]),
            [0u64; 0]
        );
        assert_eq!(
            run(&[(0, listed(Error, 1)), (5, listed(Idle, 2))]),
            [0u64; 0]
        );
        // Working between two idles the client was handed as one.
        assert_eq!(run(&[(0, listed(Idle, 1)), (5, listed(Idle, 3))]), [15]);
    }

    #[test]
    fn a_stopped_turn_is_not_told() {
        let t = Instant::now();
        // The record that says so arrives before the list does, or after.
        let mut hold = RemoteTurnEnd::default();
        hold.observe(listed(Working, 1), t);
        hold.abort();
        assert!(!hold.observe(listed(Idle, 2), t));
        assert!(!hold.release(t + FINISHED_GRACE));
        hold.observe(listed(Working, 3), t);
        assert!(hold.observe(listed(Idle, 4), t), "the next turn is told");
        hold.abort();
        assert!(!hold.release(t + FINISHED_GRACE));
        hold.observe(listed(Working, 5), t);
        assert!(hold.observe(listed(Idle, 6), t), "the next turn is told");
    }

    #[test]
    fn a_stop_heard_before_the_list_shows_the_turn_working_is_not_told() {
        let t = Instant::now();
        let mut hold = RemoteTurnEnd::default();
        hold.observe(listed(Idle, 1), t);
        hold.abort();
        // The idle listing said again, then the stopped turn's own listings.
        assert!(!hold.observe(listed(Idle, 1), t));
        assert!(!hold.observe(listed(Working, 2), t));
        assert!(!hold.observe(listed(Idle, 3), t));
        hold.observe(listed(Working, 4), t);
        assert!(hold.observe(listed(Idle, 5), t), "the next turn is told");
        // Its working state never seen: the new number is the stopped turn.
        let mut hold = RemoteTurnEnd::default();
        hold.observe(listed(Idle, 1), t);
        hold.abort();
        assert!(!hold.observe(listed(Idle, 3), t));
        hold.observe(listed(Working, 4), t);
        assert!(hold.observe(listed(Idle, 5), t), "the next turn is told");
        // It ended with a question: its idle is the stopped turn's. With an
        // error there is no idle end: the next turn, started from it, is told.
        for (state, idle) in [(Waiting, true), (Error, false)] {
            let mut hold = RemoteTurnEnd::default();
            hold.observe(listed(Working, 1), t);
            hold.abort();
            hold.observe(listed(state, 2), t);
            if idle {
                assert!(!hold.observe(listed(Idle, 3), t));
            }
            hold.observe(listed(Working, 4), t);
            assert!(hold.observe(listed(Idle, 5), t), "after {state:?}");
        }
    }

    #[test]
    fn a_stop_silences_only_the_turn_it_stopped() {
        let t = Instant::now();
        // Stopped with a background job still running: the list stays
        // working, and the next prompt's end is told.
        let mut hold = RemoteTurnEnd::default();
        hold.observe(listed(Working, 1), t);
        hold.started();
        hold.abort();
        hold.observe(listed(Working, 1), t);
        hold.started();
        assert!(hold.observe(listed(Idle, 2), t), "the new turn is told");
        // The previous end still waits when a new turn is stopped before the
        // list shows it working.
        let mut hold = RemoteTurnEnd::default();
        hold.started();
        hold.observe(listed(Working, 1), t);
        assert!(hold.observe(listed(Idle, 2), t));
        hold.started();
        hold.abort();
        assert!(!hold.release(t + FINISHED_GRACE));
        assert!(!hold.observe(listed(Working, 3), t));
        assert!(!hold.observe(listed(Idle, 4), t), "the stopped turn");
        hold.started();
        hold.observe(listed(Working, 5), t);
        assert!(hold.observe(listed(Idle, 6), t));
    }

    #[test]
    fn a_later_turn_settling_on_its_own_clears_an_earlier_stop() {
        let t = Instant::now();
        // Stopped with a background job, then offline: the next turn started
        // unseen.
        let stopped = || {
            let mut hold = RemoteTurnEnd::default();
            hold.observe(listed(Working, 1), t);
            hold.started();
            hold.abort();
            hold.observe(Listing::Offline, t);
            hold
        };
        let mut hold = stopped();
        hold.settled();
        assert!(hold.observe(listed(Idle, 3), t), "the next turn");
        assert!(hold.release(t + FINISHED_GRACE));
        assert!(!hold.release(t + FINISHED_GRACE * 2), "once");
        // No next turn: only the job ended.
        let mut hold = stopped();
        assert!(!hold.observe(listed(Idle, 2), t));
        assert!(!hold.release(t + FINISHED_GRACE));
    }

    #[test]
    fn a_replaced_conversation_takes_its_waiting_end_with_it() {
        let t = Instant::now();
        let mut hold = RemoteTurnEnd::default();
        hold.observe(listed(Working, 1), t);
        assert!(hold.observe(listed(Idle, 2), t));
        hold.replaced();
        assert!(!hold.pending());
        assert!(!hold.release(t + FINISHED_GRACE));
        // What was last listed still counts.
        assert!(!hold.observe(listed(Idle, 2), t));
        assert!(hold.reports());
        hold.observe(listed(Working, 3), t);
        assert!(hold.observe(listed(Idle, 4), t));
        // So does a stop heard before it: it was the other conversation's.
        hold.observe(listed(Working, 5), t);
        hold.abort();
        hold.replaced();
        assert!(hold.observe(listed(Idle, 6), t));
    }

    #[test]
    fn a_session_restored_by_a_restart_never_finished() {
        let off = Listing::Offline;
        let restored = |generation| Listing::Restored {
            generation: Some(generation),
        };
        // It worked when the server restarted.
        assert_eq!(
            run(&[(0, listed(Working, 1)), (2, off), (50, restored(9))]),
            [0u64; 0]
        );
        // A turn stopped or waiting to be told before it is forgotten too.
        assert_eq!(
            run(&[
                (0, listed(Working, 1)),
                (1, listed(Idle, 2)),
                (3, restored(9))
            ]),
            [0u64; 0]
        );
        // Restored, then a whole turn while disconnected (the server clears
        // the mark when it runs): told.
        assert_eq!(
            run(&[(0, restored(9)), (2, off), (50, listed(Idle, 11))]),
            [60]
        );
        // And one seen live.
        assert_eq!(
            run(&[
                (0, restored(9)),
                (5, listed(Working, 10)),
                (8, listed(Idle, 11))
            ]),
            [18]
        );
        // Restored again and again: never.
        assert_eq!(
            run(&[(0, restored(9)), (2, off), (50, restored(20))]),
            [0u64; 0]
        );
        // The list reports from a restored session too.
        let mut hold = RemoteTurnEnd::default();
        hold.observe(restored(9), Instant::now());
        assert!(hold.reports());
    }

    #[test]
    fn across_a_disconnection_the_list_after_it_decides() {
        let off = Listing::Offline;
        // It ran when the connection dropped and is idle now: told after a
        // fresh grace; still running: nothing, until it ends.
        assert_eq!(
            run(&[(0, listed(Working, 1)), (2, off), (50, listed(Idle, 2))]),
            [60]
        );
        assert_eq!(
            run(&[(0, listed(Working, 1)), (2, off), (50, listed(Working, 3))]),
            [0u64; 0]
        );
        assert_eq!(
            run(&[
                (0, listed(Working, 1)),
                (2, off),
                (50, listed(Working, 1)),
                (60, listed(Idle, 2))
            ]),
            [70]
        );
        // An end already waiting is told after the list comes back, not while
        // the connection is down.
        assert_eq!(
            run(&[
                (0, listed(Working, 1)),
                (1, listed(Idle, 2)),
                (3, off),
                (50, listed(Idle, 2))
            ]),
            [60]
        );
        // Idle before and after: a new number means a turn ran meanwhile.
        assert_eq!(
            run(&[(0, listed(Idle, 1)), (2, off), (50, listed(Idle, 3))]),
            [60]
        );
        assert_eq!(
            run(&[(0, listed(Waiting, 1)), (2, off), (50, listed(Idle, 3))]),
            [60]
        );
        assert_eq!(
            run(&[(0, listed(Idle, 1)), (2, off), (50, listed(Idle, 1))]),
            [0u64; 0]
        );
        // Without the number, that case is missed.
        assert_eq!(run(&[(0, old(Idle)), (2, off), (50, old(Idle))]), [0u64; 0]);
        // Gone when it came back.
        assert_eq!(
            run(&[(0, listed(Working, 1)), (2, off), (50, Listing::Gone)]),
            [0u64; 0]
        );
    }

    /// Switching the host session's conversation (`/resume`) changes nothing
    /// the list identifies it by: the next turn across a drop is told once.
    #[test]
    fn a_turn_after_another_conversation_was_resumed_is_told_once() {
        assert_eq!(
            run(&[
                (0, listed(Working, 1)),
                (1, listed(Idle, 2)),
                (20, listed(Idle, 2)),
                (30, listed(Working, 3)),
                (32, Listing::Offline),
                (50, listed(Idle, 4)),
                (80, listed(Idle, 4)),
            ]),
            [11, 60]
        );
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
