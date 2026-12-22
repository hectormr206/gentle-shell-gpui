//! The right-click menu of a session's row in the sidebar tree: one list of
//! actions and one builder for every kind of row, so a row kind can't miss
//! an action added to the list.

use super::tab_panel::TabMenu;
use super::*;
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

/// The row a menu opened on.
#[derive(Clone)]
pub(super) enum SessionRow {
    /// A tab of a workspace.
    Tab(TabMenu),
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
                Self::Tab(_) => ("workspace.tabs.pin", IconName::Pin),
            },
            A::Rename => ("workspace.menu.rename", IconName::Pencil),
            A::MoveUp => ("workspace.tabs.move_up", IconName::ArrowUp),
            A::MoveDown => ("workspace.tabs.move_down", IconName::ArrowDown),
            A::LeaveRunning => ("workspace.tabs.leave_running", IconName::Unlink),
            A::Close => ("workspace.tabs.close", IconName::X),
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
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, SessionRow, SessionRowAction as A, TabMenu};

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
