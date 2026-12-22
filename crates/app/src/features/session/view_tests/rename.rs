//! Renaming a tab's conversation (the tab menu's Rename, `/name`): the new
//! name shows at once, waits for an agent that isn't up yet, and nothing the
//! agent says of its old name takes it back before it has taken the new one.
//! The agent's side is played by the test, as in `sleep`.

use std::path::PathBuf;

use gpui_kit::{Entity, TestAppContext, VisualTestContext};
use serde_json::{Value, json};

use super::super::SessionView;
use super::super::state::{BackendStatus, Link};
use super::sleep::{self, Played, SESSION};
use pi_rpc::remote::relay as wire;

/// What the tab shows of its conversation's name.
fn named(view: &Entity<SessionView>, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| view.named_title())
}

/// The names the tab sent with `set_session_name`, in order.
fn renames(played: &Played) -> Vec<String> {
    played
        .sent_of("request")
        .iter()
        .filter(|request| request["command"]["type"] == "set_session_name")
        .filter_map(|request| request["command"]["name"].as_str().map(str::to_string))
        .collect()
}

/// Answer the last `command` request the tab sent with `record`'s outcome.
fn answer(
    played: &mut Played,
    view: &Entity<SessionView>,
    cx: &mut VisualTestContext,
    command: &str,
    record: Value,
) {
    let id = played
        .sent_of("request")
        .iter()
        .rev()
        .find(|request| request["command"]["type"] == command)
        .and_then(|request| request["id"].as_str().map(str::to_string))
        .unwrap_or_else(|| panic!("no {command} request to answer"));
    played
        .session
        .deliver(&wire::response(SESSION, &id, record));
    played.settle(view, cx);
}

/// `set_session_name` succeeds without data, as Pi answers it.
fn renamed() -> Value {
    json!({"type": "response", "command": "set_session_name", "success": true})
}

/// Open another saved conversation on the same backend, whose state names it
/// `name`, as `switch_session` and the state read after it answer.
fn switch_to(
    played: &mut Played,
    view: &Entity<SessionView>,
    cx: &mut VisualTestContext,
    name: &str,
) {
    view.update(cx, |view, cx| {
        view.open_session(PathBuf::from("b.jsonl"), cx)
    });
    played.settle(view, cx);
    answer(
        played,
        view,
        cx,
        "switch_session",
        json!({"type": "response", "command": "switch_session", "success": true,
               "data": {"cancelled": false}}),
    );
    answer(
        played,
        view,
        cx,
        "get_state",
        json!({"type": "response", "command": "get_state", "success": true,
               "data": {"sessionName": name}}),
    );
}

#[gpui_kit::test]
fn a_rename_shows_at_once_and_stays_once_the_agent_takes_it(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    view.update(cx, |view, cx| view.rename("  Plan del sprint ".into(), cx));
    assert_eq!(named(&view, cx).as_deref(), Some("Plan del sprint"));
    played.settle(&view, cx);
    assert_eq!(renames(&played), ["Plan del sprint"]);
    // A state read answered meanwhile still has the old name.
    view.update(cx, |view, _| {
        view.apply_state(&json!({"sessionName": "Old name"}))
    });
    assert_eq!(named(&view, cx).as_deref(), Some("Plan del sprint"));
    answer(&mut played, &view, cx, "set_session_name", renamed());
    assert_eq!(named(&view, cx).as_deref(), Some("Plan del sprint"));
    assert_eq!(renames(&played).len(), 1, "sent once");
}

#[gpui_kit::test]
fn a_refused_rename_goes_back_to_the_name_it_had(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    let before = named(&view, cx);
    view.update(cx, |view, cx| view.rename("Plan".into(), cx));
    played.settle(&view, cx);
    answer(
        &mut played,
        &view,
        cx,
        "set_session_name",
        json!({"type": "response", "command": "set_session_name", "success": false,
               "error": "no"}),
    );
    assert_eq!(named(&view, cx), before);
}

#[gpui_kit::test]
fn a_rename_before_the_agent_is_up_waits_and_is_sent_once_it_is(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    // The agent isn't up yet: nothing to send the name to.
    let up = view.update(cx, |view, _| {
        std::mem::replace(&mut view.backend.status, BackendStatus::Starting)
    });
    view.update(cx, |view, cx| view.rename("Plan".into(), cx));
    played.settle(&view, cx);
    assert!(renames(&played).is_empty());
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
    // Up: its first state still has the old name, which doesn't win.
    view.update(cx, |view, cx| {
        view.backend.status = up;
        view.refresh_state(cx);
    });
    played.settle(&view, cx);
    answer(
        &mut played,
        &view,
        cx,
        "get_state",
        json!({"type": "response", "command": "get_state", "success": true,
               "data": {"sessionName": "Old name"}}),
    );
    assert_eq!(renames(&played), ["Plan"]);
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
    answer(&mut played, &view, cx, "set_session_name", renamed());
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
    assert_eq!(renames(&played).len(), 1, "sent once");
}

#[gpui_kit::test]
fn a_rename_answered_after_switching_conversations_stays_with_the_one_it_named(
    cx: &mut TestAppContext,
) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    view.update(cx, |view, cx| view.rename("Plan A".into(), cx));
    played.settle(&view, cx);
    assert_eq!(renames(&played), ["Plan A"]);
    // Conversation B on the same backend, before A's rename is answered.
    switch_to(&mut played, &view, cx, "Plan B");
    assert_eq!(named(&view, cx).as_deref(), Some("Plan B"));
    // A's answer arrives late: it named A, not the conversation shown.
    answer(&mut played, &view, cx, "set_session_name", renamed());
    assert_eq!(named(&view, cx).as_deref(), Some("Plan B"));
    assert_eq!(renames(&played), ["Plan A"], "B is never renamed");
}

#[gpui_kit::test]
fn a_rename_still_waiting_for_the_agent_is_not_sent_to_another_conversation(
    cx: &mut TestAppContext,
) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    let up = view.update(cx, |view, _| {
        std::mem::replace(&mut view.backend.status, BackendStatus::Starting)
    });
    view.update(cx, |view, cx| view.rename("Plan A".into(), cx));
    played.settle(&view, cx);
    assert!(renames(&played).is_empty());
    view.update(cx, |view, _| view.backend.status = up);
    switch_to(&mut played, &view, cx, "Plan B");
    assert!(renames(&played).is_empty(), "A's name never reaches B");
    assert_eq!(named(&view, cx).as_deref(), Some("Plan B"));
}

/// Changing folder starts the conversation fresh: a name still waiting for
/// the old folder's agent is neither shown nor sent to the new one.
#[gpui_kit::test]
fn change_cwd_drops_a_rename_still_waiting_for_the_agent(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    let up = view.update(cx, |view, _| {
        std::mem::replace(&mut view.backend.status, BackendStatus::Starting)
    });
    view.update(cx, |view, cx| view.rename("Plan".into(), cx));
    played.settle(&view, cx);
    assert!(renames(&played).is_empty());
    let folder = std::env::temp_dir().join("elsewhere");
    view.update_in(cx, |view, window, cx| {
        // Not restarted here: the agent the new folder gets is played below.
        view.backend.started = false;
        view.change_cwd(folder, window, cx);
    });
    assert_ne!(named(&view, cx).as_deref(), Some("Plan"));
    // The new folder's agent is up and answers its first state read.
    view.update(cx, |view, cx| {
        view.backend.status = up;
        view.refresh_state(cx);
    });
    played.settle(&view, cx);
    answer(
        &mut played,
        &view,
        cx,
        "get_state",
        json!({"type": "response", "command": "get_state", "success": true, "data": {}}),
    );
    assert!(renames(&played).is_empty(), "{:?}", renames(&played));
    assert_ne!(named(&view, cx).as_deref(), Some("Plan"));
}

/// The host's snapshot of the conversation [`sleep::tab`] attached to, as a
/// new attachment (a start, a reconnect) gets it.
fn snapshot_again(played: &mut Played, view: &Entity<SessionView>, cx: &mut VisualTestContext) {
    played.session.deliver(&wire::snapshot(
        SESSION,
        json!([{"role": "user", "content": "hello"}]),
        json!({"isStreaming": false}),
        Vec::new(),
    ));
    played.settle(view, cx);
}

/// The tab's agent came up through its server: the server reads the state
/// and the messages itself and its snapshot brings them.
fn linked_to_server(view: &Entity<SessionView>, up: BackendStatus, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| {
        view.backend.status = up;
        view.workspace_linked(cx);
    });
}

#[gpui_kit::test]
fn a_rename_before_a_server_agent_is_up_is_sent_once_its_snapshot_lands(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    let up = view.update(cx, |view, _| {
        std::mem::replace(&mut view.backend.status, BackendStatus::Starting)
    });
    view.update(cx, |view, cx| view.rename("Plan".into(), cx));
    played.settle(&view, cx);
    assert!(renames(&played).is_empty());
    linked_to_server(&view, up, cx);
    played.settle(&view, cx);
    assert!(renames(&played).is_empty(), "not before its snapshot");
    snapshot_again(&mut played, &view, cx);
    assert_eq!(renames(&played), ["Plan"]);
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
    answer(&mut played, &view, cx, "set_session_name", renamed());
    assert_eq!(renames(&played), ["Plan"], "sent once");
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
}

#[gpui_kit::test]
fn a_rename_while_a_server_agent_sends_its_snapshot_waits_for_it(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    let up = BackendStatus::Ready(Link::Remote(played.session.clone()));
    linked_to_server(&view, up, cx);
    view.update(cx, |view, cx| view.rename("Plan".into(), cx));
    played.settle(&view, cx);
    assert!(renames(&played).is_empty(), "not before its snapshot");
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
    snapshot_again(&mut played, &view, cx);
    assert_eq!(renames(&played), ["Plan"]);
}

#[gpui_kit::test]
fn a_rename_waiting_is_not_sent_to_another_conversation_a_snapshot_brings(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    snap_of(
        &mut played,
        &view,
        cx,
        "a",
        json!([{"role": "user", "content": "hello"}]),
    );
    let up = view.update(cx, |view, _| {
        std::mem::replace(&mut view.backend.status, BackendStatus::Starting)
    });
    view.update(cx, |view, cx| view.rename("Plan A".into(), cx));
    played.settle(&view, cx);
    view.update(cx, |view, _| view.backend.status = up);
    // The session now holds another conversation, whose name is its own.
    played.session.deliver(&wire::snapshot(
        SESSION,
        json!([{"role": "user", "content": "another"}]),
        json!({"isStreaming": false, "sessionId": "b", "sessionName": "Plan B"}),
        Vec::new(),
    ));
    played.settle(&view, cx);
    assert_eq!(named(&view, cx).as_deref(), Some("Plan B"));
    // Nor later, once the state is read again.
    view.update(cx, |view, cx| view.refresh_state(cx));
    played.settle(&view, cx);
    answer(
        &mut played,
        &view,
        cx,
        "get_state",
        json!({"type": "response", "command": "get_state", "success": true,
               "data": {"sessionName": "Plan B"}}),
    );
    assert!(renames(&played).is_empty(), "A's name never reaches B");
    assert_eq!(named(&view, cx).as_deref(), Some("Plan B"));
}

#[gpui_kit::test]
fn a_rename_the_connection_lost_on_its_way_is_sent_again_once_reattached(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    view.update(cx, |view, cx| view.rename("Plan".into(), cx));
    played.settle(&view, cx);
    assert_eq!(renames(&played), ["Plan"]);
    // The connection goes before the agent answers.
    played.session.lost();
    played.settle(&view, cx);
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
    // Attached again: the host's snapshot, then the name goes again.
    played.reattach();
    snapshot_again(&mut played, &view, cx);
    assert_eq!(renames(&played), ["Plan", "Plan"]);
    answer(&mut played, &view, cx, "set_session_name", renamed());
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
    assert_eq!(renames(&played).len(), 2);
}

/// The host's snapshot of the attached session with `messages`, its newest
/// page, and a state that doesn't say which session it is.
fn snap(
    played: &mut Played,
    view: &Entity<SessionView>,
    cx: &mut VisualTestContext,
    messages: Value,
) {
    played.session.deliver(&wire::snapshot(
        SESSION,
        messages,
        json!({"isStreaming": false}),
        Vec::new(),
    ));
    played.settle(view, cx);
}

/// [`snap`] of the session `id`.
fn snap_of(
    played: &mut Played,
    view: &Entity<SessionView>,
    cx: &mut VisualTestContext,
    id: &str,
    messages: Value,
) {
    played.session.deliver(&wire::snapshot(
        SESSION,
        messages,
        json!({"isStreaming": false, "sessionId": id}),
        Vec::new(),
    ));
    played.settle(view, cx);
}

/// A state that doesn't say which session it is (a raw state read, another
/// backend): another conversation is told by its messages, and a name still
/// waiting for the one shown before doesn't reach it.
#[gpui_kit::test]
fn a_rename_waiting_is_not_sent_to_another_conversation_a_snapshot_without_id_brings(
    cx: &mut TestAppContext,
) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    snap(
        &mut played,
        &view,
        cx,
        json!([{"role": "user", "content": "a"}, {"role": "assistant", "content": "b"}]),
    );
    let up = view.update(cx, |view, _| {
        std::mem::replace(&mut view.backend.status, BackendStatus::Starting)
    });
    view.update(cx, |view, cx| view.rename("Plan A".into(), cx));
    played.settle(&view, cx);
    assert!(renames(&played).is_empty());
    view.update(cx, |view, _| view.backend.status = up);
    snap(
        &mut played,
        &view,
        cx,
        json!([{"role": "user", "content": "another"}, {"role": "assistant", "content": "one"}]),
    );
    assert!(renames(&played).is_empty(), "{:?}", renames(&played));
    assert_ne!(named(&view, cx).as_deref(), Some("Plan A"));
}

/// A long conversation's newest page moved on while the connection was down:
/// the same conversation, whose lost name goes again.
#[gpui_kit::test]
fn a_lost_rename_is_sent_again_when_the_newest_page_moved_on(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    snap_of(
        &mut played,
        &view,
        cx,
        "a",
        json!([{"role": "user", "content": "a"}, {"role": "assistant", "content": "b"},
               {"role": "user", "content": "c"}]),
    );
    view.update(cx, |view, cx| view.rename("Plan".into(), cx));
    played.settle(&view, cx);
    played.session.lost();
    played.settle(&view, cx);
    played.reattach();
    snap_of(
        &mut played,
        &view,
        cx,
        "a",
        json!([{"role": "assistant", "content": "b"}, {"role": "user", "content": "c"},
               {"role": "assistant", "content": "d"}]),
    );
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
    assert_eq!(renames(&played), ["Plan", "Plan"]);
}

#[gpui_kit::test]
fn reattaching_the_same_conversation_keeps_its_count(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    snap_of(
        &mut played,
        &view,
        cx,
        "a",
        json!([{"role": "user", "content": "a"}, {"role": "assistant", "content": "b"},
               {"role": "user", "content": "c"}]),
    );
    let before = view.read_with(cx, |view, _| view.conversation());
    played.session.lost();
    played.settle(&view, cx);
    played.reattach();
    // Grown while away: its newest page starts later.
    snap_of(
        &mut played,
        &view,
        cx,
        "a",
        json!([{"role": "assistant", "content": "b"}, {"role": "user", "content": "c"},
               {"role": "assistant", "content": "d"}]),
    );
    assert_eq!(view.read_with(cx, |view, _| view.conversation()), before);
}

/// A state read sent in conversation A is answered after the tab switched to
/// B: it doesn't make A's session the one B's count knows, so B's snapshot
/// keeps B's name waiting.
#[gpui_kit::test]
fn a_late_state_read_does_not_mark_the_next_conversation_as_another(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    snap_of(
        &mut played,
        &view,
        cx,
        "a",
        json!([{"role": "user", "content": "a"}]),
    );
    view.update(cx, |view, cx| view.refresh_state(cx));
    played.settle(&view, cx);
    let late = played
        .sent_of("request")
        .iter()
        .rev()
        .find(|request| request["command"]["type"] == "get_state")
        .and_then(|request| request["id"].as_str().map(str::to_string))
        .expect("a get_state request");
    // Conversation B, before A's state read is answered.
    view.update(cx, |view, cx| {
        view.open_session(PathBuf::from("b.jsonl"), cx)
    });
    played.settle(&view, cx);
    answer(
        &mut played,
        &view,
        cx,
        "switch_session",
        json!({"type": "response", "command": "switch_session", "success": true,
               "data": {"cancelled": false}}),
    );
    let before = view.read_with(cx, |view, _| view.conversation());
    played.session.deliver(&wire::response(
        SESSION,
        &late,
        json!({"type": "response", "command": "get_state", "success": true,
               "data": {"sessionId": "a"}}),
    ));
    played.settle(&view, cx);
    let up = view.update(cx, |view, _| {
        std::mem::replace(&mut view.backend.status, BackendStatus::Starting)
    });
    view.update(cx, |view, cx| view.rename("Plan B".into(), cx));
    played.settle(&view, cx);
    view.update(cx, |view, _| view.backend.status = up);
    snap_of(
        &mut played,
        &view,
        cx,
        "b",
        json!([{"role": "user", "content": "b"}]),
    );
    assert_eq!(view.read_with(cx, |view, _| view.conversation()), before);
    assert_eq!(renames(&played), ["Plan B"]);
    assert_eq!(named(&view, cx).as_deref(), Some("Plan B"));
}

/// A compaction rewrites the start of the conversation, which stays the
/// same session: a name waiting for it still goes.
#[gpui_kit::test]
fn a_rename_waiting_survives_a_compaction_of_its_conversation(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    snap_of(
        &mut played,
        &view,
        cx,
        "a",
        json!([{"role": "user", "content": "a"}, {"role": "assistant", "content": "b"}]),
    );
    let up = view.update(cx, |view, _| {
        std::mem::replace(&mut view.backend.status, BackendStatus::Starting)
    });
    view.update(cx, |view, cx| view.rename("Plan".into(), cx));
    played.settle(&view, cx);
    assert!(renames(&played).is_empty());
    view.update(cx, |view, _| view.backend.status = up);
    snap_of(
        &mut played,
        &view,
        cx,
        "a",
        json!([{"role": "compactionSummary", "summary": "a and b"},
               {"role": "user", "content": "c"}]),
    );
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
    assert_eq!(renames(&played), ["Plan"]);
}

/// The next attachment's snapshot lands before the lost request's failure
/// reaches the tab: the name still goes again, once.
#[gpui_kit::test]
fn a_lost_rename_is_sent_again_when_its_failure_comes_after_the_snapshot(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    view.update(cx, |view, cx| view.rename("Plan".into(), cx));
    played.settle(&view, cx);
    assert_eq!(renames(&played), ["Plan"]);
    played.session.lost();
    played.reattach();
    played.session.deliver(&wire::snapshot(
        SESSION,
        json!([{"role": "user", "content": "hello"}]),
        json!({"isStreaming": false}),
        Vec::new(),
    ));
    played.deliver_first(&view, cx);
    played.settle(&view, cx);
    assert_eq!(renames(&played), ["Plan", "Plan"]);
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
    answer(&mut played, &view, cx, "set_session_name", renamed());
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
    assert_eq!(renames(&played).len(), 2);
}

/// Lost again before the next attachment: nothing is sent while there is
/// none, and the name goes once the snapshot lands.
#[gpui_kit::test]
fn a_lost_rename_waits_while_the_connection_is_down(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    view.update(cx, |view, cx| view.rename("Plan".into(), cx));
    played.settle(&view, cx);
    played.session.lost();
    played.settle(&view, cx);
    assert_eq!(renames(&played), ["Plan"], "not while disconnected");
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
    played.reattach();
    snapshot_again(&mut played, &view, cx);
    assert_eq!(renames(&played), ["Plan", "Plan"]);
}

/// The session file the tab would resume on a restart.
fn file(view: &Entity<SessionView>, cx: &mut VisualTestContext) -> Option<PathBuf> {
    view.read_with(cx, |view, _| view.session_file())
}

/// `/new` replaces A's session: when B's own state read fails, the tab
/// doesn't keep A's file, which a restart would reopen in B's place.
#[gpui_kit::test]
fn a_new_session_whose_state_read_fails_does_not_keep_the_old_file(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    view.update(cx, |view, _| {
        view.session_file = Some(PathBuf::from("a.jsonl"))
    });
    view.update_in(cx, |view, window, cx| view.new_session(window, cx));
    played.settle(&view, cx);
    answer(
        &mut played,
        &view,
        cx,
        "new_session",
        json!({"type": "response", "command": "new_session", "success": true,
               "data": {"cancelled": false}}),
    );
    answer(
        &mut played,
        &view,
        cx,
        "get_state",
        json!({"type": "response", "command": "get_state", "success": false,
               "error": "no"}),
    );
    assert_eq!(file(&view, cx), None);
}

/// A state read sent in A and answered after the tab switched to B names A:
/// neither A's file nor A's name becomes B's.
#[gpui_kit::test]
fn a_late_state_read_does_not_give_the_next_conversation_its_file_or_name(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    view.update(cx, |view, cx| view.refresh_state(cx));
    played.settle(&view, cx);
    let late = played
        .sent_of("request")
        .iter()
        .rev()
        .find(|request| request["command"]["type"] == "get_state")
        .and_then(|request| request["id"].as_str().map(str::to_string))
        .expect("a get_state request");
    view.update(cx, |view, cx| {
        view.open_session(PathBuf::from("b.jsonl"), cx)
    });
    played.settle(&view, cx);
    answer(
        &mut played,
        &view,
        cx,
        "switch_session",
        json!({"type": "response", "command": "switch_session", "success": true,
               "data": {"cancelled": false}}),
    );
    played.session.deliver(&wire::response(
        SESSION,
        &late,
        json!({"type": "response", "command": "get_state", "success": true,
               "data": {"sessionFile": "a.jsonl", "sessionName": "Plan A"}}),
    ));
    played.settle(&view, cx);
    assert_eq!(file(&view, cx), Some(PathBuf::from("b.jsonl")));
    assert_ne!(named(&view, cx).as_deref(), Some("Plan A"));
}

/// The view shown before had one message: its start still tells another
/// conversation without ids, so a name waiting for it doesn't reach that one.
#[gpui_kit::test]
fn a_rename_waiting_is_not_sent_to_another_conversation_after_a_one_message_view(
    cx: &mut TestAppContext,
) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    snap(
        &mut played,
        &view,
        cx,
        json!([{"role": "user", "content": "a"}]),
    );
    let up = view.update(cx, |view, _| {
        std::mem::replace(&mut view.backend.status, BackendStatus::Starting)
    });
    view.update(cx, |view, cx| view.rename("Plan A".into(), cx));
    played.settle(&view, cx);
    assert!(renames(&played).is_empty());
    view.update(cx, |view, _| view.backend.status = up);
    snap(
        &mut played,
        &view,
        cx,
        json!([{"role": "user", "content": "b"}]),
    );
    assert!(renames(&played).is_empty(), "{:?}", renames(&played));
    assert_ne!(named(&view, cx).as_deref(), Some("Plan A"));
}

/// The same one-message conversation shown again (a reconnect), or grown
/// since, is still the one the name waits for.
#[gpui_kit::test]
fn a_rename_waiting_still_goes_to_a_one_message_conversation_shown_again(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    snap(
        &mut played,
        &view,
        cx,
        json!([{"role": "user", "content": "a"}]),
    );
    let up = view.update(cx, |view, _| {
        std::mem::replace(&mut view.backend.status, BackendStatus::Starting)
    });
    view.update(cx, |view, cx| view.rename("Plan A".into(), cx));
    played.settle(&view, cx);
    view.update(cx, |view, _| view.backend.status = up);
    snap(
        &mut played,
        &view,
        cx,
        json!([{"role": "user", "content": "a"}, {"role": "assistant", "content": "b"}]),
    );
    assert_eq!(renames(&played), ["Plan A"]);
    assert_eq!(named(&view, cx).as_deref(), Some("Plan A"));
}

/// Start switching to saved conversation B; its answer is left to the test.
fn start_switch(played: &mut Played, view: &Entity<SessionView>, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| {
        view.open_session(PathBuf::from("b.jsonl"), cx)
    });
    played.settle(view, cx);
}

fn switched(ok: bool) -> Value {
    if ok {
        json!({"type": "response", "command": "switch_session", "success": true,
               "data": {"cancelled": false}})
    } else {
        json!({"type": "response", "command": "switch_session", "success": false,
               "error": "no"})
    }
}

/// A name given while the switch to B is on its way is B's: the agent, which
/// still holds A, gets it only once it holds B.
#[gpui_kit::test]
fn a_rename_during_a_switch_goes_to_the_conversation_switched_to(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    start_switch(&mut played, &view, cx);
    view.update(cx, |view, cx| view.rename("Plan B".into(), cx));
    played.settle(&view, cx);
    assert!(renames(&played).is_empty(), "not while the agent holds A");
    assert_eq!(named(&view, cx).as_deref(), Some("Plan B"));
    answer(&mut played, &view, cx, "switch_session", switched(true));
    answer(
        &mut played,
        &view,
        cx,
        "get_state",
        json!({"type": "response", "command": "get_state", "success": true, "data": {}}),
    );
    assert_eq!(renames(&played), ["Plan B"]);
    assert_eq!(named(&view, cx).as_deref(), Some("Plan B"));
    answer(&mut played, &view, cx, "set_session_name", renamed());
    assert_eq!(named(&view, cx).as_deref(), Some("Plan B"));
    assert_eq!(renames(&played).len(), 1, "sent once");
}

/// The switch fails: the tab stays on A, and the name given meanwhile, which
/// the tab showed, is A's now; it goes to A only once the tab is back on it.
#[gpui_kit::test]
fn a_rename_during_a_switch_that_fails_stays_with_the_conversation_kept(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    let before = view.read_with(cx, |view, _| view.conversation());
    start_switch(&mut played, &view, cx);
    view.update(cx, |view, cx| view.rename("Plan B".into(), cx));
    played.settle(&view, cx);
    assert!(renames(&played).is_empty(), "not while switching");
    answer(&mut played, &view, cx, "switch_session", switched(false));
    assert_eq!(view.read_with(cx, |view, _| view.conversation()), before);
    assert_eq!(named(&view, cx).as_deref(), Some("Plan B"));
    assert_eq!(renames(&played), ["Plan B"]);
    answer(&mut played, &view, cx, "set_session_name", renamed());
    assert_eq!(named(&view, cx).as_deref(), Some("Plan B"));
    assert_eq!(renames(&played).len(), 1, "sent once");
}

/// A name sent before the switch and taken while it is on its way named A,
/// which the agent still held: a switch that fails keeps the tab on A, named.
#[gpui_kit::test]
fn a_rename_answered_during_a_switch_that_fails_names_the_conversation_kept(
    cx: &mut TestAppContext,
) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    view.update(cx, |view, cx| view.rename("Plan A".into(), cx));
    played.settle(&view, cx);
    assert_eq!(renames(&played), ["Plan A"]);
    start_switch(&mut played, &view, cx);
    answer(&mut played, &view, cx, "set_session_name", renamed());
    answer(&mut played, &view, cx, "switch_session", switched(false));
    assert_eq!(named(&view, cx).as_deref(), Some("Plan A"));
    assert_eq!(renames(&played), ["Plan A"], "sent once");
}

/// The same answer before a switch that succeeds: the name stays A's and B,
/// which has none, shows none.
#[gpui_kit::test]
fn a_rename_answered_during_a_switch_never_names_the_conversation_switched_to(
    cx: &mut TestAppContext,
) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    view.update(cx, |view, cx| view.rename("Plan A".into(), cx));
    played.settle(&view, cx);
    start_switch(&mut played, &view, cx);
    answer(&mut played, &view, cx, "set_session_name", renamed());
    answer(&mut played, &view, cx, "switch_session", switched(true));
    answer(
        &mut played,
        &view,
        cx,
        "get_state",
        json!({"type": "response", "command": "get_state", "success": true, "data": {}}),
    );
    assert_eq!(named(&view, cx), None);
    assert_eq!(renames(&played), ["Plan A"], "B is never renamed");
}

/// `/reload` while a switch is unanswered follows the session again: the
/// attachment before never answers that switch, so a name given afterwards
/// goes to the new one instead of waiting for it.
#[gpui_kit::test]
fn a_rename_after_a_reload_during_a_switch_is_not_left_waiting(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    start_switch(&mut played, &view, cx);
    view.update_in(cx, |view, window, cx| view.restart_backend(window, cx));
    played.settle(&view, cx);
    // The test plays the host of the new attachment from here on.
    played.session = view.read_with(cx, |view, _| match view.link() {
        Some(Link::Remote(session)) => session,
        _ => panic!("the tab is not following its session"),
    });
    played.reattach();
    view.update(cx, |view, cx| view.rename("Plan".into(), cx));
    played.settle(&view, cx);
    assert_eq!(
        renames(&played),
        ["Plan"],
        "not left waiting for the switch"
    );
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
}

/// The same restart with a name still on its way to A: the tab resumes A,
/// counted as A again, so the name is still A's and shown.
#[gpui_kit::test]
fn a_name_on_its_way_when_a_restart_interrupts_a_switch_stays_with_the_conversation_resumed(
    cx: &mut TestAppContext,
) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    let before = view.read_with(cx, |view, _| view.conversation());
    view.update(cx, |view, cx| view.rename("Plan A".into(), cx));
    played.settle(&view, cx);
    assert_eq!(renames(&played), ["Plan A"]);
    start_switch(&mut played, &view, cx);
    view.update_in(cx, |view, window, cx| view.restart_backend(window, cx));
    played.settle(&view, cx);
    assert_eq!(view.read_with(cx, |view, _| view.conversation()), before);
    assert_eq!(named(&view, cx).as_deref(), Some("Plan A"));
}

/// A name given while the connection to the server is down waits for it:
/// nothing can take it yet, and the snapshot of the next attachment sends it.
#[gpui_kit::test]
fn a_rename_while_the_connection_is_down_waits_for_it(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    played.session.lost();
    played.settle(&view, cx);
    view.update(cx, |view, cx| view.rename("Plan".into(), cx));
    played.settle(&view, cx);
    assert!(renames(&played).is_empty(), "nothing to send it to");
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
    played.reattach();
    snapshot_again(&mut played, &view, cx);
    assert_eq!(renames(&played), ["Plan"]);
    answer(&mut played, &view, cx, "set_session_name", renamed());
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
    assert_eq!(renames(&played).len(), 1, "sent once");
}

/// The same when the tab hasn't heard yet that the connection is down: the
/// request fails without leaving, and its failure is no refusal.
#[gpui_kit::test]
fn a_rename_the_connection_never_took_is_kept_before_the_tab_hears_it_is_down(
    cx: &mut TestAppContext,
) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    played.session.lost();
    // Not settled: the request fails before the tab is told it reconnects.
    view.update(cx, |view, cx| view.rename("Plan".into(), cx));
    played.settle(&view, cx);
    assert!(renames(&played).is_empty(), "nothing to send it to");
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
    played.reattach();
    snapshot_again(&mut played, &view, cx);
    assert_eq!(renames(&played), ["Plan"]);
    assert_eq!(named(&view, cx).as_deref(), Some("Plan"));
}

/// `/new`: the same wait, for the new session.
#[gpui_kit::test]
fn a_rename_during_a_new_session_goes_to_the_new_one(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    view.update_in(cx, |view, window, cx| view.new_session(window, cx));
    played.settle(&view, cx);
    view.update(cx, |view, cx| view.rename("Plan B".into(), cx));
    played.settle(&view, cx);
    assert!(renames(&played).is_empty(), "not while the agent holds A");
    answer(
        &mut played,
        &view,
        cx,
        "new_session",
        json!({"type": "response", "command": "new_session", "success": true,
               "data": {"cancelled": false}}),
    );
    answer(
        &mut played,
        &view,
        cx,
        "get_state",
        json!({"type": "response", "command": "get_state", "success": true, "data": {}}),
    );
    assert_eq!(renames(&played), ["Plan B"]);
    assert_eq!(named(&view, cx).as_deref(), Some("Plan B"));
}

/// A state read of A answered while the switch to B is on its way is still
/// the conversation shown: a switch that fails keeps it.
#[gpui_kit::test]
fn a_state_read_answered_during_a_switch_that_fails_is_kept(cx: &mut TestAppContext) {
    let (view, mut played, cx) = sleep::tab(vec![sleep::listed(false)], cx);
    view.update(cx, |view, cx| view.refresh_state(cx));
    played.settle(&view, cx);
    start_switch(&mut played, &view, cx);
    answer(
        &mut played,
        &view,
        cx,
        "get_state",
        json!({"type": "response", "command": "get_state", "success": true,
               "data": {"sessionName": "Plan A", "sessionFile": "a.jsonl"}}),
    );
    answer(&mut played, &view, cx, "switch_session", switched(false));
    assert_eq!(named(&view, cx).as_deref(), Some("Plan A"));
    assert_eq!(file(&view, cx), Some(PathBuf::from("a.jsonl")));
}
