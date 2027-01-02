//! Sessions a stopped server cut, going on by themselves once it is back.
//!
//! Off unless the machine's owner says `gentle-shell-server
//! continue-interrupted on`. The server never repeats a tool call itself: it
//! writes one message to each of those sessions, and its agent looks at what
//! was done before it goes on.

use std::path::Path;

use serde_json::{Value, json};

use super::{Asked, Server, State, now_ms};
use crate::saved::{self, Saved};

/// Whether they go on, in the state folder: `true` or `false`.
const FILE: &str = "continue-interrupted.json";

/// What each one is told. Only the agent reads what it asks for, and the
/// person sees it in the conversation as any other message.
pub(crate) const MESSAGE: &str = "[Automatic message from Gentle Shell, not written by the user] The Gentle Shell server on this machine stopped while you were working and is running again. Your last turn was cut, and the background commands and subagents you had may have ended without telling you. Check the real state first (files, processes, results): something may have finished or been left halfway, so don't repeat an action before you know that it isn't done and that repeating it is safe. Then go on with what you were doing, in the language of this conversation. If nothing was left to do, say so in one line.";

/// How many times a session is told within [`WINDOW`]: a server that keeps
/// stopping, maybe because of what the session does, doesn't start it again
/// for ever.
const MOST: usize = 3;
const WINDOW: u64 = 60 * 60 * 1000;

/// What decides whether a session goes on, kept in `sessions.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Continues {
    /// The last stop cut it. `interrupted` outlives later stops, for a
    /// person to see: one left so on purpose never goes on by itself.
    pub cut: bool,
    /// It was waiting for an answer when the server stopped: it is the
    /// person who goes on.
    pub unanswered: bool,
    /// When it was told (Unix ms), the last [`WINDOW`].
    pub told: Vec<u64>,
}

impl Continues {
    pub fn to_json(&self, entry: &mut Value) {
        if self.cut {
            entry["cut"] = json!(true);
        }
        if self.unanswered {
            entry["unanswered"] = json!(true);
        }
        if !self.told.is_empty() {
            entry["continued"] = json!(self.told);
        }
    }

    pub fn from_json(entry: &Value) -> Self {
        let told = entry["continued"].as_array();
        Self {
            cut: entry["cut"] == true,
            unanswered: entry["unanswered"] == true,
            told: told
                .into_iter()
                .flatten()
                .filter_map(Value::as_u64)
                .collect(),
        }
    }

    /// Note that it is told at `now`; whether it may be.
    fn tell(&mut self, now: u64) -> bool {
        self.told.retain(|at| now.saturating_sub(*at) < WINDOW);
        let may = self.told.len() < MOST;
        if may {
            self.told.push(now);
        }
        may
    }
}

/// Whether the session saved as `entry`, brought back awake on `resume`, was
/// cut with nobody to wait for. A bot's assignment is its owner's to start.
fn goes_on(entry: &Saved, resume: Option<&str>) -> bool {
    entry.interrupted
        && entry.continues.cut
        && !entry.hibernated
        && !entry.continues.unanswered
        && entry.bot_id.is_none()
        && resume.is_some()
}

/// Whether the owner let them go on.
pub(crate) fn enabled(dir: &Path) -> bool {
    let path = dir.join(FILE);
    let read = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).map_err(|error| error.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.to_string()),
    };
    read.unwrap_or_else(|error| {
        eprintln!("could not read {}: {error}", path.display());
        false
    })
}

/// Let them go on, or not, from the next time a server starts.
pub(crate) fn enable(dir: &Path, on: bool) -> anyhow::Result<()> {
    saved::write_private(&dir.join(FILE), &json!(on).to_string())
}

impl Server {
    /// The sessions of `saved` that go on by themselves, when the owner let
    /// them. What a person asks later needs none of this.
    pub(super) fn to_go_on(&self, entry: &Saved, resume: Option<&str>) -> bool {
        goes_on(entry, resume) && enabled(self.dir())
    }

    /// Tell each of `sessions`, just brought back, to go on. It is saved
    /// before it is told, or not told: without the count, a server that keeps
    /// stopping would tell it for ever.
    pub(super) fn go_on(&self, sessions: &[String]) {
        for id in sessions {
            let mut state = self.state.lock().unwrap();
            let Some(session) = state.session(id).filter(|session| {
                // Someone was faster, or it didn't come back well.
                session.interrupted && session.awake() && session.ended.is_none()
            }) else {
                continue;
            };
            if !session.continues.tell(now_ms()) {
                session.continues.cut = false;
                state.persist(&self.saved_path());
                eprintln!("session {id}: cut {MOST} times in an hour, left for its user");
                continue;
            }
            let told = state
                .save(&self.saved_path())
                .map_err(|error| format!("{error:#}"))
                .and_then(|()| self.tell_to_go_on(&mut state, id));
            match told {
                // Its `agent_start` says that it took it.
                Ok(()) => eprintln!("session {id}: cut by the last stop, asked to go on"),
                Err(why) => eprintln!("session {id}: could not be asked to go on: {why}"),
            }
        }
    }

    /// As a client's prompt: it waits for the agent to take its permission
    /// mode, and is dropped when it doesn't. No client has the number 0.
    fn tell_to_go_on(&self, state: &mut State, id: &str) -> Result<(), String> {
        let asked = Asked {
            client: 0,
            attachment: 0,
            id: String::new(),
            order: self.next(),
            pure_read: false,
            command: json!({"type": "prompt", "message": MESSAGE}),
        };
        self.write_asked(state, id, asked, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_is_told_three_times_an_hour_at_most() {
        let mut continues = Continues::default();
        let hour = 60 * 60 * 1000;
        let told = [0, 1, 2, 3, hour - 1, hour].map(|at| continues.tell(at));
        assert_eq!(told, [true, true, true, false, false, true]);
    }

    #[test]
    fn only_a_cut_session_with_its_conversation_goes_on() {
        let on = |resume: Option<&str>, change: fn(&mut Saved)| {
            let mut entry = Saved {
                id: "a".into(),
                title: "web".into(),
                cwd: "/web".into(),
                session_file: None,
                launch: None,
                agent: None,
                bot_id: None,
                hibernated: false,
                asleep_since: None,
                permissions: Default::default(),
                profile: None,
                interrupted: true,
                continues: Continues {
                    cut: true,
                    ..Continues::default()
                },
            };
            change(&mut entry);
            goes_on(&entry, resume)
        };
        let entry = |change| on(Some("/c.jsonl"), change);
        assert!(entry(|_| ()));
        assert!(!on(None, |_| ()));
        assert!(!entry(|entry| entry.interrupted = false));
        assert!(!entry(|entry| entry.continues.cut = false));
        assert!(!entry(|entry| entry.hibernated = true));
        assert!(!entry(|entry| entry.continues.unanswered = true));
        assert!(!entry(|entry| entry.bot_id = Some("b".into())));
    }
}
