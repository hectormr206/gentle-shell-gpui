//! The right-click menu of a session's row in the sidebar tree: one list of
//! actions, so a row kind can't miss one added to it. The builder is
//! `Workspace::tab_actions_menu`, in `tab_panel`.

use super::sidebars::{MachineTarget, row_id, row_item};
use super::tab_panel::TabMenu;
use super::*;

/// Declares the actions and [`SessionRowAction::ALL`] from one list, so none
/// can be left out of the menu. Declaration order is menu order.
macro_rules! session_row_actions {
    ($($action:ident),+ $(,)?) => {
        /// An action of a session row's menu. Every row kind decides on each
        /// one in [`SessionRow::availability`]: no wildcard arm there.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(super) enum SessionRowAction {
            $($action),+
        }

        impl SessionRowAction {
            const ALL: &[Self] = &[$(Self::$action),+];
        }
    };
}

session_row_actions!(Pin, Rename, MoveUp, MoveDown, LeaveRunning, Close);

/// A group header's actions and [`GroupAction::ALL`], in menu order.
macro_rules! group_actions {
    ($($action:ident),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(super) enum GroupAction {
            $($action),+
        }

        impl GroupAction {
            pub(super) const ALL: &[Self] = &[$(Self::$action),+];
        }
    };
}

group_actions!(Rename, Badge, NewWorkspace, Ungroup);

/// The header a group menu opened on.
#[derive(Clone)]
pub(super) enum GroupRow {
    /// A project group of this computer's workspaces.
    Project(String),
    /// Another machine's sessions of one folder.
    Folder {
        machine: String,
        path: String,
        connected: bool,
    },
}

impl GroupRow {
    pub(super) fn availability(&self, action: GroupAction) -> Availability {
        use Availability::{Enabled, Hidden};
        use GroupAction as A;
        match self {
            Self::Project(_) => match action {
                A::Rename | A::Badge | A::NewWorkspace | A::Ungroup => Enabled,
            },
            Self::Folder { connected, .. } => match action {
                // The group is named by the folder its sessions run in.
                A::Rename => Hidden,
                // Nothing keeps a folder's look; its workspace has a badge.
                A::Badge => Hidden,
                // Adds the folder as a workspace, which starts an agent in it.
                A::NewWorkspace => Availability::enabled_if(*connected),
                // Where sessions run groups them: they can't be ungrouped.
                A::Ungroup => Hidden,
            },
        }
    }
}

impl SessionRowAction {
    /// Actions of the same group sit together; a separator parts groups.
    fn group(self) -> u8 {
        match self {
            Self::Pin | Self::Rename => 0,
            Self::MoveUp | Self::MoveDown => 1,
            Self::LeaveRunning | Self::Close => 2,
        }
    }
}

/// Whether a row's menu offers an action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Availability {
    Enabled,
    Disabled,
    Hidden,
}

impl Availability {
    fn enabled_if(enabled: bool) -> Self {
        if enabled {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }
}

/// One line of the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Entry {
    Separator,
    Item(SessionRowAction, bool),
}

/// What an action does on a session with no tab of its own. By default it
/// opens the session and does what a tab's row does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OnListed {
    OpenFirst,
    End,
    Disabled,
    Hidden,
    /// It moves within its list, without opening.
    Move(isize),
}

impl OnListed {
    fn of(action: SessionRowAction, target: &MachineTarget) -> Self {
        use MachineTarget::{Session, Shell};
        use SessionRowAction as A;
        match action {
            A::Pin => match target {
                Session(_) | Shell { pane: Some(_), .. } => Self::OpenFirst,
                // Attaching a shell answers later: pin it once it is open.
                Shell { pane: None, .. } => Self::Disabled,
            },
            A::Rename => match target {
                Session(_) => Self::OpenFirst,
                // A terminal isn't renamed, as its tab isn't.
                Shell { .. } => Self::Disabled,
            },
            // Nothing to open first: closing it ends it.
            A::Close => Self::End,
            // Its list's order, not a tab's.
            A::MoveUp => Self::Move(-1),
            A::MoveDown => Self::Move(1),
            // It already runs with no tab.
            A::LeaveRunning => Self::Hidden,
        }
    }
}

/// The row a menu opened on.
#[derive(Clone)]
pub(super) enum SessionRow {
    /// A tab of a workspace.
    Tab(TabMenu),
    /// A machine's session row with no tab of its own.
    Listed(RemoteRow),
}

/// The session a remote row shows.
#[derive(Clone)]
pub(super) struct RemoteRow {
    pub target: MachineTarget,
    /// Its agent is at work or waiting for an answer.
    pub working: bool,
    /// Whether it can go up, and down, in its list; none when that list
    /// can't be reordered.
    pub moves: Option<(bool, bool)>,
}

impl SessionRow {
    pub(super) fn availability(&self, action: SessionRowAction) -> Availability {
        use Availability::{Disabled, Enabled, Hidden};
        use SessionRowAction as A;
        match self {
            Self::Tab(tab) => match action {
                A::Pin => Enabled,
                // Only an agent's conversation has a name.
                A::Rename => Availability::enabled_if(tab.can_rename),
                // Horizontal tabs are dragged instead.
                A::MoveUp | A::MoveDown if tab.compact => Hidden,
                A::MoveUp => Availability::enabled_if(tab.can_up),
                A::MoveDown => Availability::enabled_if(tab.can_down),
                A::LeaveRunning if !tab.on_server => Hidden,
                A::LeaveRunning => Enabled,
                A::Close => Enabled,
            },
            Self::Listed(row) => match OnListed::of(action, &row.target) {
                OnListed::OpenFirst | OnListed::End => Enabled,
                OnListed::Disabled => Disabled,
                OnListed::Hidden => Hidden,
                OnListed::Move(to) => match row.moves {
                    None => Hidden,
                    Some((up, down)) => Availability::enabled_if(if to < 0 { up } else { down }),
                },
            },
        }
    }

    /// What the row's Close item says.
    pub(super) fn close_text(&self) -> &'static str {
        match self {
            Self::Tab(_) => "workspace.tabs.close",
            Self::Listed(RemoteRow {
                target: MachineTarget::Session(_),
                ..
            }) => "workspace.machines.end_session",
            Self::Listed(_) => "terminal.relay.end",
        }
    }

    /// The menu's lines, in order.
    pub(super) fn entries(&self) -> Vec<Entry> {
        let mut entries = Vec::new();
        let mut group = None;
        for &action in SessionRowAction::ALL {
            let availability = self.availability(action);
            if availability == Availability::Hidden {
                continue;
            }
            if group.is_some_and(|group| group != action.group()) {
                entries.push(Entry::Separator);
            }
            group = Some(action.group());
            entries.push(Entry::Item(action, availability == Availability::Enabled));
        }
        entries
    }
}

impl Workspace {
    /// Do what `action` of `row`'s menu says.
    pub(super) fn run_session_action(
        &mut self,
        row: &SessionRow,
        action: SessionRowAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use SessionRowAction as A;
        match row {
            SessionRow::Tab(tab) => {
                let (space, id) = (tab.space, tab.id);
                match action {
                    A::Pin => self.toggle_tab_pin(space, id, cx),
                    A::Rename => self.rename_tab_from_menu(space, id, window, cx),
                    A::MoveUp | A::MoveDown => {
                        let direction = if action == A::MoveUp { -1 } else { 1 };
                        // A tab listed under a machine moves in that list.
                        match self.machine_target(id) {
                            Some(target) => self.move_machine_row(&target, direction, cx),
                            None => self.move_tab_by(space, id, direction, cx),
                        }
                    }
                    A::LeaveRunning => self.leave_tab_running(space, id, window, cx),
                    A::Close => self.close_tab_by_id(id, window, cx),
                }
            }
            SessionRow::Listed(remote) => match OnListed::of(action, &remote.target) {
                OnListed::OpenFirst => {
                    self.open_then(&remote.target, action, window, cx);
                }
                OnListed::End => match &remote.target {
                    MachineTarget::Session(at) => {
                        self.close_session_row(at.clone(), remote.working, window, cx)
                    }
                    shell @ MachineTarget::Shell { .. } => self.end_shell(shell, window, cx),
                },
                OnListed::Move(direction) => self.move_machine_row(&remote.target, direction, cx),
                OnListed::Disabled | OnListed::Hidden => {}
            },
        }
    }

    /// Open what `target` shows, then do `action` as its tab's row would.
    pub(super) fn open_then(
        &mut self,
        target: &MachineTarget,
        action: SessionRowAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_machine_row(target, window, cx);
        let pane = match target {
            MachineTarget::Session(at) => self.remote_session_pane(&at.machine, &at.session, cx),
            MachineTarget::Shell { pane, .. } => *pane,
        };
        let Some((space, index)) = pane.and_then(|pane| self.pane_location(pane)) else {
            return;
        };
        let tab = &self.spaces[space].tabs[index];
        let row = SessionRow::Tab(TabMenu {
            space,
            id: tab.id,
            can_rename: matches!(target, MachineTarget::Session(_)),
            pinned: tab.pinned,
            can_up: false,
            can_down: false,
            compact: true,
            on_server: self.tab_runs_on_server(tab, cx),
        });
        // After whatever focus opening it settles on: a name field keeps it.
        cx.defer_in(window, move |this, window, cx| {
            this.run_session_action(&row, action, window, cx);
        });
    }

    /// Right-click on a machine's row with no tab of its own.
    pub(super) fn open_session_menu(
        &mut self,
        target: MachineTarget,
        working: bool,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (machine, item) = row_item(&target);
        if self.open_rows_menu(row_id(&machine, &item), position, window, cx) {
            return;
        }
        let row = self.listed_row(target, working);
        let weak = cx.entity().downgrade();
        self.open_owned_menu(
            "tab-menu",
            position,
            move |menu, _, cx| Self::session_row_menu(menu, weak, row, cx),
            window,
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, MachineTarget, RemoteRow, SessionRow, SessionRowAction as A, TabMenu};
    use crate::features::remote::SessionRef;

    fn remote() -> RemoteRow {
        RemoteRow {
            target: MachineTarget::Session(SessionRef {
                machine: "key".into(),
                machine_name: "box".into(),
                session: "s".into(),
                title: "s".into(),
            }),
            working: false,
            moves: None,
        }
    }

    fn tab(compact: bool, on_server: bool, can_rename: bool) -> SessionRow {
        SessionRow::Tab(TabMenu {
            space: 0,
            id: 1,
            can_rename,
            pinned: false,
            can_up: false,
            can_down: true,
            compact,
            on_server,
        })
    }

    #[test]
    fn a_folder_group_offers_only_what_applies_to_it() {
        use super::{Availability as V, GroupAction, GroupRow};
        let offered = |row: GroupRow| -> Vec<(GroupAction, V)> {
            GroupAction::ALL
                .iter()
                .map(|&action| (action, row.availability(action)))
                .filter(|(_, how)| *how != V::Hidden)
                .collect()
        };
        assert_eq!(offered(GroupRow::Project("g".into())).len(), 4);
        for (connected, how) in [(true, V::Enabled), (false, V::Disabled)] {
            let folder = GroupRow::Folder {
                machine: "key".into(),
                path: "/srv/a".into(),
                connected,
            };
            assert_eq!(offered(folder), [(GroupAction::NewWorkspace, how)]);
        }
    }

    #[test]
    fn a_listed_terminal_only_ends() {
        use Entry::{Item, Separator};
        let row = SessionRow::Listed(RemoteRow {
            target: MachineTarget::Shell {
                machine: "key".into(),
                id: "t".into(),
                pane: None,
            },
            working: false,
            moves: None,
        });
        assert_eq!(
            row.entries(),
            [
                Item(A::Pin, false),
                Item(A::Rename, false),
                Separator,
                Item(A::Close, true)
            ]
        );
        assert_eq!(row.close_text(), "terminal.relay.end");
    }

    #[test]
    fn a_session_with_no_tab_offers_what_opening_it_first_allows() {
        use Entry::{Item, Separator};
        assert_eq!(
            SessionRow::Listed(remote()).entries(),
            [
                Item(A::Pin, true),
                Item(A::Rename, true),
                Separator,
                Item(A::Close, true)
            ]
        );
    }

    #[test]
    fn a_local_rows_menu_keeps_its_entries_order_and_rules() {
        use Entry::{Item, Separator};
        assert_eq!(
            tab(false, true, true).entries(),
            [
                Item(A::Pin, true),
                Item(A::Rename, true),
                Separator,
                Item(A::MoveUp, false),
                Item(A::MoveDown, true),
                Separator,
                Item(A::LeaveRunning, true),
                Item(A::Close, true),
            ]
        );
        assert_eq!(
            tab(true, false, false).entries(),
            [
                Item(A::Pin, true),
                Item(A::Rename, false),
                Separator,
                Item(A::Close, true),
            ]
        );
    }
}
