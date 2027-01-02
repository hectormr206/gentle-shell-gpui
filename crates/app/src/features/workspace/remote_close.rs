//! Closing a tab whose agent runs on another machine: ask, end it there, or
//! leave it running. A tab whose agent this app's own server runs, or a
//! server that offers the undo window, keeps its own close and is never
//! asked about. The answer can be remembered as Configuration's Remote row
//! (`gentle_core::remote_tab_close`, `remoteTabClose` in `settings.json`).

use std::cell::Cell;
use std::rc::Rc;

use gentle_core::remote_tab_close::RemoteTabClose;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::DialogFooter;

use super::panes::close_warnings;
use super::sidebars::MachineTarget;
use super::*;
use crate::features::remote::SessionRef;
use crate::shared::language;
use crate::shared::themes;

/// The choice in force.
pub(super) struct Choice(pub(super) RemoteTabClose);

impl Global for Choice {}

/// Read the saved choice.
pub fn init(cx: &mut App) {
    let saved = themes::store_path()
        .and_then(|path| themes::read_key(&path, RemoteTabClose::SETTINGS_KEY))
        .map(|value| RemoteTabClose::from_json(&value))
        .unwrap_or_default();
    cx.set_global(Choice(saved));
}

pub fn choice(cx: &App) -> RemoteTabClose {
    cx.try_global::<Choice>()
        .map_or_else(RemoteTabClose::default, |choice| choice.0)
}

/// Choose and save. Written at once (a click, a small file): background
/// writes could land out of order and keep an older choice.
pub fn set_choice(choice: RemoteTabClose, cx: &mut App) {
    cx.set_global(Choice(choice));
    let Some(path) = themes::store_path() else {
        return;
    };
    if let Err(err) = themes::write_key(&path, RemoteTabClose::SETTINGS_KEY, choice.to_json()) {
        eprintln!(
            "gentle-shell-gpui: could not save what closing another machine's tab does: {err}"
        );
    }
}

/// What to do with the answer to the close question.
type Answer =
    Rc<dyn Fn(&mut Workspace, RemoteTabClose, bool, &mut Window, &mut Context<Workspace>)>;

/// A remote agent, as its machine's key and its session.
type Agent = (String, String);

/// How to close a tab's or a pane's remote agents: the answer; the agents
/// that needed one when it was asked (or, remembered, when the close
/// started), the only ones it applies to; and, when it was just asked, all
/// the agents the question was about. A remembered one covers any.
#[derive(Clone)]
pub(super) struct CloseAnswer {
    answer: RemoteTabClose,
    asking: Vec<Agent>,
    covered: Option<Vec<Agent>>,
}

#[cfg(test)]
impl CloseAnswer {
    /// An answer not tied to the agents of one question.
    pub(super) fn remembered(answer: RemoteTabClose, asking: Vec<Agent>) -> Self {
        Self {
            answer,
            asking,
            covered: None,
        }
    }
}

/// Whether End was said, and closing now would reach an agent it wasn't
/// said of.
fn beyond_question(answer: RemoteTabClose, covered: Option<&[Agent]>, agents: &[Agent]) -> bool {
    answer == RemoteTabClose::End
        && covered.is_some_and(|covered| agents.iter().any(|agent| !covered.contains(agent)))
}

/// What the question says and its two answers.
#[derive(Clone)]
struct Question {
    title: String,
    description: String,
    leave: String,
    end: String,
    /// The "Close anyway?" lines that go with it, if any.
    warnings: String,
}

impl Question {
    /// Over one tab or session `title`, running on `machine`.
    fn one(title: &str, machine: &str, cx: &App) -> Self {
        Self {
            title: language::text(cx, "workspace.remote_close.title").replace("{}", title),
            description: language::text(cx, "workspace.remote_close.why").replace("{}", machine),
            leave: language::text(cx, "workspace.remote_close.leave").replace("{}", machine),
            end: language::text(cx, "workspace.remote_close.end").replace("{}", machine),
            warnings: String::new(),
        }
    }

    /// Over a selection with `agents` running on other machines.
    fn many(agents: usize, cx: &App) -> Self {
        let why = if agents == 1 {
            language::text(cx, "workspace.remote_close.many.why_one")
        } else {
            language::text(cx, "workspace.remote_close.many.why").replace("{}", &agents.to_string())
        };
        Self {
            title: language::text(cx, "workspace.remote_close.many.title"),
            description: why,
            leave: language::text(cx, "workspace.remote_close.many.leave"),
            end: language::text(cx, "workspace.remote_close.many.end"),
            warnings: String::new(),
        }
    }
}

/// Whether a listed session is asked about before it ends: another machine's
/// one at work or waiting, or one whose status isn't known (the machine is
/// away, no longer lists it, or doesn't say). Read when the action runs.
fn listed_needs_asking(at: &SessionRef, cx: &App) -> bool {
    use gentle_core::remote_machines::Tone;
    if at.machine == gentle_core::remote_machines::THIS_MACHINE {
        return false;
    }
    crate::features::remote::get(cx)
        .and_then(|state| {
            // Until it lists again, what it listed before is old news.
            let machine = state
                .machines()
                .iter()
                .find(|m| m.saved.fingerprint == at.machine && m.sessions_known())?;
            let info = machine.sessions.iter().find(|i| i.id == at.session)?;
            machine.status(info)
        })
        .is_none_or(|status| matches!(status.tone, Tone::Working | Tone::Waiting))
}

/// Remember `answer` for the next close, when it is one.
fn remember_choice(answer: RemoteTabClose, cx: &mut App) {
    if matches!(answer, RemoteTabClose::End | RemoteTabClose::Leave) {
        set_choice(answer, cx);
    }
}

/// End listed session `at` on its machine.
pub(super) fn end_listed(at: &SessionRef, window: &mut Window, cx: &mut App) {
    if let Err(why) = crate::features::remote::close_session(&at.machine, &at.session, None, cx) {
        window.push_notification(Notification::error(why), cx);
    }
}

impl Workspace {
    /// Before closing tab `index`: ask how to close an agent that its
    /// machine wouldn't close on its own, or take the remembered answer.
    /// `None` when a question was opened and the close waits for it; else
    /// the answer to apply once the close is confirmed
    /// ([`Self::settle_remote_close`]).
    pub(super) fn ask_remote_close(
        &mut self,
        space: usize,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<CloseAnswer> {
        let Some((id, question, close)) = self.remote_close_question(space, index, cx) else {
            return Some(CloseAnswer {
                answer: RemoteTabClose::Ask,
                asking: Vec::new(),
                covered: None,
            });
        };
        match choice(cx) {
            RemoteTabClose::Ask => {
                self.ask_tab_close_question(space, (id, question, close), window, cx);
                None
            }
            answer => Some(CloseAnswer {
                answer,
                covered: None,
                ..close
            }),
        }
    }

    /// The question over tab `index`, with its id and what its answer is
    /// about: none when no agent of it needs an answer.
    fn remote_close_question(
        &self,
        space: usize,
        index: usize,
        cx: &App,
    ) -> Option<(usize, Question, CloseAnswer)> {
        let tab = self.spaces.get(space)?.tabs.get(index)?;
        if !tab.is_built() {
            return None;
        }
        let leaves = tab.leaves();
        let asking = self.panes_needing_answer(&leaves, cx);
        let question = match &asking[..] {
            [] => return None,
            [pane] => {
                let agent = self.pane_agent(*pane, cx)?;
                let machine = agent.read(cx).remote_machine()?;
                Question::one(&self.pane_title(*pane), machine, cx)
            }
            _ => Question::many(asking.len(), cx),
        };
        let close = CloseAnswer {
            answer: RemoteTabClose::Ask,
            asking: self.agents_of(&asking, cx),
            covered: Some(self.agents_of(&leaves, cx)),
        };
        Some((tab.id, question, close))
    }

    /// The question over `pane`, when its agent needs an answer.
    fn pane_close_question(&self, pane: PaneId, cx: &App) -> Option<(Question, CloseAnswer)> {
        let agent = self.pane_agent(pane, cx)?;
        let agent = agent.read(cx);
        if !agent.close_needs_asking(cx) {
            return None;
        }
        let question = Question::one(&self.pane_title(pane), agent.remote_machine()?, cx);
        let agents = self.agents_of(&[pane], cx);
        let close = CloseAnswer {
            answer: RemoteTabClose::Ask,
            asking: agents.clone(),
            covered: Some(agents),
        };
        Some((question, close))
    }

    /// The remote agents of `panes`.
    pub(super) fn agents_of(&self, panes: &[PaneId], cx: &App) -> Vec<Agent> {
        panes
            .iter()
            .filter_map(|&pane| {
                let agent = self.pane_agent(pane, cx)?;
                let at = agent.read(cx).remote_session()?;
                Some((at.machine.clone(), at.session.clone()))
            })
            .collect()
    }

    /// Those of `panes` whose agent needs an answer now: a later reconnect
    /// can change that, so it is read before anything is asked.
    pub(super) fn panes_needing_answer(&self, panes: &[PaneId], cx: &App) -> Vec<PaneId> {
        panes
            .iter()
            .copied()
            .filter(|&pane| {
                self.pane_agent(pane, cx)
                    .is_some_and(|agent| agent.read(cx).close_needs_asking(cx))
            })
            .collect()
    }

    /// Apply `close` to the agents it is about that are still in the tab:
    /// leave them running there, or end them there. False, asking again, when
    /// End would reach an agent the question didn't cover.
    pub(super) fn settle_remote_close(
        &mut self,
        space: usize,
        index: usize,
        close: &CloseAnswer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab) = self.spaces.get(space).and_then(|s| s.tabs.get(index)) else {
            return true;
        };
        let leaves = tab.leaves();
        let agents = self.agents_of(&leaves, cx);
        if beyond_question(close.answer, close.covered.as_deref(), &agents) {
            // Once the confirmation just accepted has closed.
            cx.defer_in(window, move |this, window, cx| {
                if let Some(asked) = this.remote_close_question(space, index, cx) {
                    this.ask_tab_close_question(space, asked, window, cx);
                }
            });
            return false;
        }
        self.apply_remote_close(&leaves, close, cx);
        true
    }

    /// Apply `close` to those of `panes` still holding an agent it is about.
    fn apply_remote_close(&mut self, panes: &[PaneId], close: &CloseAnswer, cx: &mut App) {
        for &pane in panes {
            let held = self.agents_of(&[pane], cx);
            if !held.iter().any(|agent| close.asking.contains(agent)) {
                continue;
            }
            let Some(agent) = self.pane_agent(pane, cx) else {
                continue;
            };
            agent.update(cx, |agent, _| match close.answer {
                RemoteTabClose::End => agent.end_on_close(),
                RemoteTabClose::Leave => agent.leave_running(),
                RemoteTabClose::Ask => {}
            });
        }
    }

    /// The person answered the question: remember it when asked, apply it,
    /// and go on closing the tab.
    pub(super) fn answer_remote_tab_close(
        &mut self,
        space: usize,
        id: usize,
        close: CloseAnswer,
        remember: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if remember {
            remember_choice(close.answer, cx);
        }
        let Some(index) = self
            .spaces
            .get(space)
            .and_then(|s| s.tabs.iter().position(|tab| tab.id == id))
        else {
            return;
        };
        let leaves = self.spaces[space].tabs[index].leaves();
        let unsaved = self.unsaved_titles(leaves.clone(), cx);
        let busy = self.busy_titles(leaves, cx);
        self.close_tab_after_checks(space, index, (unsaved, busy), close, window, cx);
    }

    /// The × of a session row under a machine: a session open as a tab closes
    /// as that tab does; a listed one at work, or of unknown status, asks
    /// first; an idle one ends.
    pub(super) fn close_session_row(
        &mut self,
        at: SessionRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(pane) = self.remote_session_pane(&at.machine, &at.session, cx)
            && let Some((space, index)) = self.pane_location(pane)
        {
            let tab = &self.spaces[space].tabs[index];
            if tab.state.len() == 1 {
                self.close_tab_by_id(tab.id, window, cx);
            } else {
                // Only its pane; a pane closes in the shown workspace.
                self.reveal_pane(pane, window, cx);
                self.close_pane(pane, window, cx);
            }
            return;
        }
        // One of this machine's stops at once, as it always has.
        let here = at.machine == gentle_core::remote_machines::THIS_MACHINE;
        if here || !listed_needs_asking(&at, cx) || choice(cx) == RemoteTabClose::End {
            end_listed(&at, window, cx);
            return;
        }
        let (title, machine) = (at.title.clone(), at.machine_name.clone());
        let answer = move |_: &mut Self,
                           answer: RemoteTabClose,
                           remember: bool,
                           window: &mut Window,
                           cx: &mut Context<Self>| {
            if remember {
                remember_choice(answer, cx);
            }
            // Left running, it stays listed: nothing to do.
            if answer == RemoteTabClose::End {
                end_listed(&at, window, cx);
            }
        };
        let question = Question::one(&title, &machine, cx);
        self.remote_close_dialog(question, Rc::new(answer), window, cx);
    }

    /// Close a selection that reaches another machine: tabs `ids`, of any
    /// workspace, and the machine rows `rows` with no tab. False, doing
    /// nothing, for one of `space`'s own tabs with no remote agent.
    pub(super) fn close_remote_selection(
        &mut self,
        space: usize,
        ids: &[usize],
        rows: &[MachineTarget],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let local = rows.is_empty()
            && ids.iter().all(|id| {
                self.spaces
                    .get(space)
                    .is_some_and(|s| s.tabs.iter().any(|tab| tab.id == *id))
            })
            && self
                .remote_panes(&self.selection_panes(ids, rows, cx), cx)
                .is_empty();
        if !local {
            self.close_selection(ids.to_vec(), rows.to_vec(), None, None, window, cx);
        }
        !local
    }

    /// The panes closing the selection closes: its built tabs' and those
    /// following its machine rows.
    fn selection_panes(&self, ids: &[usize], rows: &[MachineTarget], cx: &App) -> Vec<PaneId> {
        let mut panes: Vec<PaneId> = self
            .spaces
            .iter()
            .flat_map(|space| &space.tabs)
            .filter(|tab| ids.contains(&tab.id) && tab.is_built())
            .flat_map(Tab::leaves)
            .collect();
        for pane in rows.iter().filter_map(|row| self.target_pane(row, cx)) {
            if !panes.contains(&pane) {
                panes.push(pane);
            }
        }
        panes
    }

    /// Those of `panes` whose agent runs on another machine.
    fn remote_panes(&self, panes: &[PaneId], cx: &App) -> Vec<PaneId> {
        panes
            .iter()
            .copied()
            .filter(|pane| {
                self.pane_agent(*pane, cx)
                    .is_some_and(|agent| agent.read(cx).remote_machine().is_some())
            })
            .collect()
    }

    /// Close the selection. With the choice Ask and an agent a single close
    /// would ask about, one question covers it all, its warnings included;
    /// else "Close anyway?" as for tabs, after which everything is looked at
    /// again. `asked` is the question's answer; `confirmed`, once a warning
    /// was accepted, the panes that needed an answer when it opened.
    fn close_selection(
        &mut self,
        ids: Vec<usize>,
        rows: Vec<MachineTarget>,
        asked: Option<(RemoteTabClose, Vec<Agent>)>,
        confirmed: Option<Vec<PaneId>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panes = self.selection_panes(&ids, &rows, cx);
        let remote = self.remote_panes(&panes, cx);
        let needs_asking = self.panes_needing_answer(&remote, cx);
        let listed: Vec<&SessionRef> = rows
            .iter()
            .filter(|row| self.target_pane(row, cx).is_none())
            .filter_map(|row| match row {
                MachineTarget::Session(at) => Some(at),
                MachineTarget::Shell { .. } => None,
            })
            .collect();
        // The remote agents closing it now reaches: End was said only of
        // those the question covered.
        let mut agents = self.agents_of(&remote, cx);
        agents.extend(
            listed
                .iter()
                .map(|at| (at.machine.clone(), at.session.clone())),
        );
        let uncovered = asked
            .as_ref()
            .is_some_and(|(answer, covered)| beyond_question(*answer, Some(covered), &agents));
        let asked = asked.map(|(answer, _)| answer).filter(|_| !uncovered);
        let choice = asked.unwrap_or_else(|| choice(cx));
        if asked.is_none() {
            let unsaved = self.unsaved_titles(panes.clone(), cx);
            if uncovered
                || choice == RemoteTabClose::Ask
                    && (!needs_asking.is_empty()
                        || listed.iter().any(|at| listed_needs_asking(at, cx)))
            {
                let elsewhere = listed
                    .iter()
                    .filter(|at| at.machine != gentle_core::remote_machines::THIS_MACHINE)
                    .count();
                let mut question = Question::many(remote.len() + elsewhere, cx);
                // This computer's own agents; the question covers the others.
                let busy = self.busy_titles(
                    panes.iter().copied().filter(|pane| !remote.contains(pane)),
                    cx,
                );
                let warnings = close_warnings(&unsaved, &busy, cx);
                question.warnings = warnings;
                let answer = move |this: &mut Self,
                                   answer: RemoteTabClose,
                                   remember: bool,
                                   window: &mut Window,
                                   cx: &mut Context<Self>| {
                    if remember {
                        remember_choice(answer, cx);
                    }
                    let asked = Some((answer, agents.clone()));
                    this.close_selection(ids.clone(), rows.clone(), asked, None, window, cx);
                };
                self.remote_close_dialog(question, Rc::new(answer), window, cx);
                return;
            }
            let busy = self.busy_titles(panes.clone(), cx);
            if confirmed.is_none() && !(unsaved.is_empty() && busy.is_empty()) {
                self.confirm_close(unsaved, busy, window, cx, move |this, window, cx| {
                    let confirmed = Some(needs_asking.clone());
                    this.close_selection(ids.clone(), rows.clone(), None, confirmed, window, cx);
                });
                return;
            }
        }

        let needs_asking = confirmed.unwrap_or(needs_asking);
        for pane in remote {
            let Some(agent) = self.pane_agent(pane, cx) else {
                continue;
            };
            let asks = needs_asking.contains(&pane);
            agent.update(cx, |agent, _| match choice {
                // Picked in the question, it leaves every one of them.
                RemoteTabClose::Leave if asks || asked.is_some() => agent.leave_running(),
                RemoteTabClose::End if asks => agent.end_on_close(),
                _ => {}
            });
        }
        // Rows with no tab of their own.
        for row in &rows {
            let pane = self.target_pane(row, cx);
            match row {
                MachineTarget::Session(at) => match pane {
                    Some(pane) => {
                        self.reveal_pane(pane, window, cx);
                        self.close_pane_now(pane, window, cx);
                    }
                    // Left running, another machine's stays listed; this
                    // computer's ends, as its × does.
                    None if choice == RemoteTabClose::Leave
                        && at.machine != gentle_core::remote_machines::THIS_MACHINE => {}
                    None => end_listed(at, window, cx),
                },
                // A shell is no agent: it ends as its × does, unless the
                // question was answered "leave".
                MachineTarget::Shell { .. } if asked == Some(RemoteTabClose::Leave) => {}
                MachineTarget::Shell { .. } => self.end_shell(row, window, cx),
            }
        }
        for space in (0..self.spaces.len()).rev() {
            let tabs: Vec<usize> = self.spaces[space]
                .tabs
                .iter()
                .filter(|tab| ids.contains(&tab.id))
                .map(|tab| tab.id)
                .collect();
            if !tabs.is_empty() {
                self.close_tab_ids_now(space, &tabs, window, cx);
            }
        }
        self.clear_tab_selection(cx);
    }

    /// Closing one pane asks, or applies the remembered answer, as closing
    /// its tab does; then "Close anyway?", and only then the answer applies.
    pub(super) fn close_agent_pane(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((question, close)) = self.pane_close_question(pane, cx) else {
            let close = CloseAnswer {
                answer: RemoteTabClose::Ask,
                asking: Vec::new(),
                covered: None,
            };
            self.close_pane_checked(pane, close, window, cx);
            return;
        };
        match choice(cx) {
            RemoteTabClose::Ask => {
                self.ask_pane_close_question(pane, (question, close), window, cx);
            }
            answer => {
                let close = CloseAnswer {
                    answer,
                    covered: None,
                    ..close
                };
                self.close_pane_checked(pane, close, window, cx);
            }
        }
    }

    fn ask_tab_close_question(
        &mut self,
        space: usize,
        (id, question, close): (usize, Question, CloseAnswer),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = move |this: &mut Self,
                           answer: RemoteTabClose,
                           remember: bool,
                           window: &mut Window,
                           cx: &mut Context<Self>| {
            let close = CloseAnswer {
                answer,
                ..close.clone()
            };
            this.answer_remote_tab_close(space, id, close, remember, window, cx);
        };
        self.remote_close_dialog(question, Rc::new(answer), window, cx);
    }

    fn ask_pane_close_question(
        &mut self,
        pane: PaneId,
        (question, close): (Question, CloseAnswer),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = move |this: &mut Self,
                           answer: RemoteTabClose,
                           remember: bool,
                           window: &mut Window,
                           cx: &mut Context<Self>| {
            if remember {
                remember_choice(answer, cx);
            }
            let close = CloseAnswer {
                answer,
                ..close.clone()
            };
            this.close_pane_checked(pane, close, window, cx);
        };
        self.remote_close_dialog(question, Rc::new(answer), window, cx);
    }

    /// "Close anyway?" for `pane` when it needs it, then apply `close` and
    /// close it; asking again instead when End would reach another agent
    /// than the one asked about.
    fn close_pane_checked(
        &mut self,
        pane: PaneId,
        close: CloseAnswer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let unsaved = self.unsaved_titles([pane], cx);
        let busy = self.busy_titles([pane], cx);
        let then = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            let agents = this.agents_of(&[pane], cx);
            if beyond_question(close.answer, close.covered.as_deref(), &agents) {
                // Once the dialog just accepted has closed.
                cx.defer_in(window, move |this, window, cx| {
                    if let Some(asked) = this.pane_close_question(pane, cx) {
                        this.ask_pane_close_question(pane, asked, window, cx);
                    }
                });
                return;
            }
            this.apply_remote_close(&[pane], &close, cx);
            this.close_pane_now(pane, window, cx);
        };
        if unsaved.is_empty() && busy.is_empty() {
            then(self, window, cx);
        } else {
            self.confirm_close(unsaved, busy, window, cx, then);
        }
    }

    /// "Close “<tab>”?" over the workspace: leave the agent running on its
    /// machine (the safe primary), end it there (destructive), or cancel.
    /// It `says` what else there is to know. The checkbox remembers the answer
    /// for other machines, as `answered` is told with it.
    pub(super) fn ask_remote_close_question(
        &mut self,
        title: String,
        machine: String,
        says: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        answered: impl Fn(&mut Self, RemoteTabClose, bool, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let mut question = Question::one(&title, &machine, cx);
        if !says.is_empty() {
            question.description = format!("{} {says}", question.description);
        }
        self.remote_close_dialog(question, Rc::new(answered), window, cx);
    }

    /// The question itself; `answer` runs with what was chosen, and whether
    /// to remember it.
    fn remote_close_dialog(
        &mut self,
        question: Question,
        answer: Answer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let remember = Rc::new(Cell::new(false));
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let Question {
                title,
                description,
                leave,
                end,
                warnings,
            } = question.clone();
            let cancel = language::text(cx, "workspace.remote_close.cancel");
            let (leaving, ending) = (this.clone(), this.clone());
            let (leave_answer, end_answer) = (answer.clone(), answer.clone());
            let (leave_remember, end_remember) = (remember.clone(), remember.clone());
            let why = description.clone();
            alert
                .title(title)
                .description(description)
                .child(
                    div()
                        .pt_2()
                        .debug_selector(move || format!("remote-close-why: {why}"))
                        .child(
                            Checkbox::new("remote-close-remember")
                                .small()
                                .checked(remember.get())
                                .label(language::text(cx, "workspace.remote_close.remember"))
                                .on_click({
                                    let remember = remember.clone();
                                    move |checked: &bool, window, _| {
                                        remember.set(*checked);
                                        window.refresh();
                                    }
                                }),
                        ),
                )
                .child(
                    div()
                        .pt_1()
                        .text_xs()
                        .text_color(ui::faint())
                        .child(language::text(cx, "workspace.remote_close.remember_hint")),
                )
                .child(div().when(!warnings.is_empty(), |d| {
                    let text = warnings.clone();
                    d.debug_selector(move || format!("remote-close-warnings: {text}"))
                        .pt_1()
                        .child(warnings)
                }))
                .footer(
                    DialogFooter::new()
                        .justify_center()
                        .child(
                            Button::new("remote-close-leave")
                                .debug_selector(|| "remote-close-leave".into())
                                .primary()
                                .label(leave)
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = leaving.update(cx, |this, cx| {
                                        leave_answer(
                                            this,
                                            RemoteTabClose::Leave,
                                            leave_remember.get(),
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        )
                        .child(
                            Button::new("remote-close-end")
                                .debug_selector(|| "remote-close-end".into())
                                .danger()
                                .label(end)
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = ending.update(cx, |this, cx| {
                                        end_answer(
                                            this,
                                            RemoteTabClose::End,
                                            end_remember.get(),
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        )
                        .child(
                            Button::new("remote-close-cancel")
                                .debug_selector(|| "remote-close-cancel".into())
                                .label(cancel)
                                .on_click(move |_, window, cx| window.close_dialog(cx)),
                        ),
                )
        });
    }
}
