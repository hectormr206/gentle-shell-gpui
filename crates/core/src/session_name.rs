//! A name the person gives a conversation (the tab menu's Rename, `/name`):
//! the tab shows it at once, before its agent has taken it, and keeps it
//! while the agent isn't up yet to take it. Until the agent answers, what
//! the agent says of its old name (a state read, an event) doesn't take it
//! back; a refusal does.
//!
//! The name belongs to the conversation it was given in, counted as the tab
//! counts them: once the tab shows another one on the same backend, the name
//! is neither shown nor sent there. Restarting the same conversation keeps
//! its count, so the name still waits for it.

/// The name chosen for a conversation and not yet answered by its agent.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PendingName {
    name: Option<String>,
    /// The conversation it names.
    conversation: u64,
    /// Sent, and its answer still on its way.
    sent: bool,
    /// Which choice it is, counted over every choice: an answer clears only
    /// the choice it answers, even when an earlier one had the same text.
    generation: u64,
}

impl PendingName {
    /// The person chose `name` for `conversation`: trimmed, an empty one is
    /// no name and changes nothing. A later choice replaces one still
    /// waiting, whichever conversation that one named.
    pub fn choose(&mut self, conversation: u64, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        *self = Self {
            name: Some(name.to_string()),
            conversation,
            sent: false,
            generation: self.generation + 1,
        };
        true
    }

    /// The name `conversation` shows over the agent's own, until the agent
    /// answers.
    pub fn shown(&self, conversation: u64) -> Option<&str> {
        self.name
            .as_deref()
            .filter(|_| self.conversation == conversation)
    }

    /// The name to send now to the agent showing `conversation`: one waiting
    /// for it and not on its way already, with the choice it is, which its
    /// answer gives back to [`Self::answered`].
    pub fn take_to_send(&mut self, conversation: u64) -> Option<(u64, String)> {
        if self.sent {
            return None;
        }
        let name = self.shown(conversation)?.to_string();
        self.sent = true;
        Some((self.generation, name))
    }

    /// The agent answered the request that sent choice `generation` for
    /// `conversation`, taking it or not: it no longer waits, unless another
    /// name was chosen meanwhile (the same text chosen again included).
    pub fn answered(&mut self, conversation: u64, generation: u64) {
        if self.shown(conversation).is_some() && self.generation == generation {
            self.forget();
        }
    }

    /// Nothing waits any more (the conversation it named is gone). The
    /// choices keep their count, so a late answer to one never clears a
    /// later one.
    pub fn forget(&mut self) {
        self.name = None;
        self.sent = false;
    }

    /// The tab stays on conversation `to` after all (a switch away from it
    /// failed): a name still waiting for `from`, the one it was switching
    /// to, is `to`'s, shown and sent there.
    pub fn move_to(&mut self, from: u64, to: u64) {
        if self.shown(from).is_some() {
            self.conversation = to;
        }
    }

    /// The backend it was sent to went away before answering (a restart):
    /// the name waits to be sent to the next one.
    pub fn resend(&mut self) {
        self.sent = false;
    }
}

#[cfg(test)]
mod tests {
    use super::PendingName;

    /// The conversation the tab shows in these tests.
    const A: u64 = 3;
    /// Another one on the same backend.
    const B: u64 = 4;

    #[test]
    fn a_chosen_name_shows_at_once_and_is_sent_once() {
        let mut pending = PendingName::default();
        assert!(pending.choose(A, "  Plan del sprint "));
        assert_eq!(pending.shown(A), Some("Plan del sprint"));
        let (sent, name) = pending.take_to_send(A).unwrap();
        assert_eq!(name, "Plan del sprint");
        assert_eq!(pending.take_to_send(A), None, "already on its way");
        assert_eq!(pending.shown(A), Some("Plan del sprint"));
        pending.answered(A, sent);
        assert_eq!(pending.shown(A), None);
        assert_eq!(pending.take_to_send(A), None);
    }

    #[test]
    fn an_empty_name_changes_nothing() {
        let mut pending = PendingName::default();
        assert!(!pending.choose(A, "   "));
        assert_eq!(pending, PendingName::default());
        pending.choose(A, "Plan");
        assert!(!pending.choose(A, ""));
        assert_eq!(pending.shown(A), Some("Plan"));
    }

    #[test]
    fn a_later_name_outlives_the_answer_to_an_earlier_one() {
        let mut pending = PendingName::default();
        pending.choose(A, "First");
        let (first, name) = pending.take_to_send(A).unwrap();
        assert_eq!(name, "First");
        pending.choose(A, "Second");
        pending.answered(A, first);
        assert_eq!(pending.shown(A), Some("Second"));
        assert_eq!(pending.take_to_send(A).unwrap().1, "Second");
    }

    #[test]
    fn only_the_answer_to_the_latest_choice_clears_it_even_with_the_same_text() {
        let mut pending = PendingName::default();
        pending.choose(A, "First");
        let first = pending.take_to_send(A).unwrap();
        pending.choose(A, "Second");
        let second = pending.take_to_send(A).unwrap();
        pending.choose(A, "First");
        let last = pending.take_to_send(A).unwrap();
        assert_eq!(last.1, "First");
        pending.answered(A, first.0);
        assert_eq!(pending.shown(A), Some("First"), "the first answer is stale");
        pending.answered(A, second.0);
        assert_eq!(pending.shown(A), Some("First"), "so is the second");
        pending.answered(A, last.0);
        assert_eq!(pending.shown(A), None);
    }

    #[test]
    fn a_name_sent_to_a_backend_that_went_away_is_sent_again() {
        let mut pending = PendingName::default();
        pending.choose(A, "Plan");
        let (sent, _) = pending.take_to_send(A).unwrap();
        pending.resend();
        let (again, name) = pending.take_to_send(A).unwrap();
        assert_eq!((again, name.as_str()), (sent, "Plan"), "the same choice");
        pending.answered(A, sent);
        assert_eq!(pending.shown(A), None);
    }

    #[test]
    fn a_name_is_neither_shown_nor_sent_in_another_conversation() {
        let mut pending = PendingName::default();
        pending.choose(A, "Plan A");
        assert_eq!(pending.shown(B), None);
        assert_eq!(pending.take_to_send(B), None);
        // Still A's, should the tab go back to it.
        assert_eq!(pending.take_to_send(A).unwrap().1, "Plan A");
    }

    #[test]
    fn a_name_moved_to_another_conversation_is_shown_and_sent_there() {
        let mut pending = PendingName::default();
        pending.choose(B, "Plan");
        pending.move_to(B, A);
        assert_eq!(pending.shown(B), None);
        assert_eq!(pending.shown(A), Some("Plan"));
        let (sent, name) = pending.take_to_send(A).unwrap();
        assert_eq!(name, "Plan");
        pending.answered(A, sent);
        assert_eq!(pending.shown(A), None);
    }

    #[test]
    fn only_a_name_for_the_conversation_moved_from_moves() {
        let mut pending = PendingName::default();
        pending.choose(A, "Plan");
        pending.move_to(B, 7);
        assert_eq!(pending.shown(A), Some("Plan"));
        assert_eq!(pending.shown(7), None);
    }

    #[test]
    fn an_answer_for_another_conversation_leaves_the_name_waiting() {
        let mut pending = PendingName::default();
        pending.choose(A, "Plan");
        let (sent, _) = pending.take_to_send(A).unwrap();
        pending.answered(B, sent);
        assert_eq!(pending.shown(A), Some("Plan"));
        pending.answered(A, sent);
        assert_eq!(pending.shown(A), None);
    }
}
