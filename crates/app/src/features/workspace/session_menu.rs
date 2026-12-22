//! The right-click menu of a session's row in the sidebar tree: one list of
//! actions and one builder for every kind of row, so a row kind can't miss
//! an action added to the list.

use super::tab_panel::TabMenu;
use super::*;
use crate::features::remote::{self, SessionRef};
use crate::shared::language;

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
    EndSession,
    Hidden,
}

impl OnListed {
    fn of(action: SessionRowAction) -> Self {
        use SessionRowAction as A;
        match action {
            A::Pin | A::Rename => Self::OpenFirst,
            // Nothing to open first: closing it ends it.
            A::Close => Self::EndSession,
            // The row keeps its machine's order: moving a tab wouldn't move it.
            A::MoveUp | A::MoveDown => Self::Hidden,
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
    pub at: SessionRef,
    /// Its agent is at work or waiting for an answer.
    pub working: bool,
}

impl SessionRow {
    pub(super) fn availability(&self, action: SessionRowAction) -> Availability {
        use Availability::{Enabled, Hidden};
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
            Self::Listed(_) => match OnListed::of(action) {
                OnListed::OpenFirst | OnListed::EndSession => Enabled,
                OnListed::Hidden => Hidden,
            },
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

    fn label(&self, action: SessionRowAction) -> (&'static str, IconName) {
        use SessionRowAction as A;
        match action {
            A::Pin => match self {
                Self::Tab(tab) if tab.pinned => ("workspace.tabs.unpin", IconName::PinOff),
                Self::Tab(_) | Self::Listed(_) => ("workspace.tabs.pin", IconName::Pin),
            },
            A::Rename => ("workspace.menu.rename", IconName::Pencil),
            A::MoveUp => ("workspace.tabs.move_up", IconName::ArrowUp),
            A::MoveDown => ("workspace.tabs.move_down", IconName::ArrowDown),
            A::LeaveRunning => ("workspace.tabs.leave_running", IconName::Unlink),
            A::Close => match self {
                Self::Tab(_) => ("workspace.tabs.close", IconName::X),
                // No tab to close: it ends the session.
                Self::Listed(_) => ("workspace.machines.end_session", IconName::X),
            },
        }
    }
}

impl Workspace {
    /// Pin, rename, move and close one tab of the shown workspace. Sidebar
    /// rows keep Move up / Move down; horizontal tabs use `compact` to omit
    /// them.
    pub(super) fn tab_actions_menu(
        menu: PopupMenu,
        weak: WeakEntity<Self>,
        tab: TabMenu,
        cx: &App,
    ) -> PopupMenu {
        Self::session_row_menu(menu, weak, SessionRow::Tab(tab), cx)
    }

    /// The menu of a session's row, whatever its kind.
    pub(super) fn session_row_menu(
        menu: PopupMenu,
        weak: WeakEntity<Self>,
        row: SessionRow,
        cx: &App,
    ) -> PopupMenu {
        row.entries()
            .into_iter()
            .fold(menu, |menu, entry| match entry {
                Entry::Separator => menu.separator(),
                Entry::Item(action, enabled) => {
                    let (key, icon) = row.label(action);
                    let (weak, row) = (weak.clone(), row.clone());
                    menu.item(
                        PopupMenuItem::new(language::text(cx, key))
                            .icon(Icon::new(icon))
                            .disabled(!enabled)
                            .on_click(move |_, window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.run_session_action(&row, action, window, cx)
                                });
                            }),
                    )
                }
            })
    }

    /// Do what `action` of `row`'s menu says.
    fn run_session_action(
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
                    A::MoveUp => self.move_tab_by(space, id, -1, cx),
                    A::MoveDown => self.move_tab_by(space, id, 1, cx),
                    A::LeaveRunning => self.leave_tab_running(space, id, window, cx),
                    A::Close => self.close_tab_by_id(id, window, cx),
                }
            }
            SessionRow::Listed(remote) => match OnListed::of(action) {
                OnListed::OpenFirst => {
                    self.open_then(remote.at.clone(), action, window, cx);
                }
                OnListed::EndSession => {
                    self.close_session_row(remote.at.clone(), remote.working, window, cx)
                }
                OnListed::Hidden => {}
            },
        }
    }

    /// Open session `at`, then do `action` as its tab's row would.
    fn open_then(
        &mut self,
        at: SessionRef,
        action: SessionRowAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.on_open_remote_session(&remote::OpenSession(at.clone()), window, cx);
        let Some((space, index)) = self
            .remote_session_pane(&at.machine, &at.session, cx)
            .and_then(|pane| self.pane_location(pane))
        else {
            return;
        };
        let tab = &self.spaces[space].tabs[index];
        let row = SessionRow::Tab(TabMenu {
            space,
            id: tab.id,
            can_rename: true,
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

    /// Right-click on a machine's session row with no tab of its own.
    pub(super) fn open_session_menu(
        &mut self,
        at: SessionRef,
        working: bool,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = SessionRow::Listed(RemoteRow { at, working });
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
    use super::{Entry, RemoteRow, SessionRef, SessionRow, SessionRowAction as A, TabMenu};

    fn remote() -> RemoteRow {
        RemoteRow {
            at: SessionRef {
                machine: "key".into(),
                machine_name: "box".into(),
                session: "s".into(),
                title: "s".into(),
            },
            working: false,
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
