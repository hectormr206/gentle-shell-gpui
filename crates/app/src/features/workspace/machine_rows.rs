//! What the rows under another machine share with a workspace's tab rows:
//! ⌘/Ctrl and Shift selection with its menu, and an order given by hand,
//! kept on this computer over the machine's own.

use gentle_core::remote_tab_close::RemoteTabClose;

use super::remote_close::{choice, end_listed};
use super::session_menu::{RemoteRow, SessionRow, SessionRowAction};
use super::sidebars::{MachineTarget, row_id, row_item};
use super::*;
use crate::features::remote::SessionRef;
use crate::features::workspaces::MachineItem;
use crate::shared::language;

/// A drawn row's place in a list that can be reordered.
#[derive(Clone)]
pub(super) struct Place {
    /// The list: a machine workspace (`w:<root>`) or a folder group
    /// (`f:<folder>`).
    pub container: String,
    /// The list's rows of this kind, as drawn.
    pub items: Vec<MachineItem>,
    pub at: usize,
}

impl Place {
    /// Whether the row can go up, and down.
    pub fn moves(&self) -> (bool, bool) {
        (self.at > 0, self.at + 1 < self.items.len())
    }
}

/// The selected rows, when any of them is under a machine.
#[derive(Clone)]
struct Picked {
    /// Tabs, of any workspace.
    tabs: Vec<usize>,
    /// Machine rows with no tab row of their own.
    rows: Vec<MachineTarget>,
}

impl Workspace {
    // ── Selection ─────────────────────────────────────────────────────────

    /// Whether `id` is a row drawn under a machine.
    pub(super) fn is_machine_row(&self, id: usize) -> bool {
        self.tab_list
            .machine_rows
            .borrow()
            .iter()
            .any(|row| row.id == id)
    }

    /// The rows drawn under the machines, in order.
    pub(super) fn machine_row_ids(&self) -> Vec<usize> {
        self.tab_list
            .machine_rows
            .borrow()
            .iter()
            .map(|row| row.id)
            .collect()
    }

    /// A click on the machine row `id`. With ⌘/Ctrl or Shift it selects, as
    /// on a tab row, and returns true: nothing is to open. A plain click only
    /// starts the next selection there.
    pub(super) fn select_machine_row(
        &mut self,
        id: usize,
        event: &ClickEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let platform = super::tab_panel::platform_select_modifier(event, cx);
        let shift = event.modifiers().shift;
        let space = self.current;
        let mut order: Vec<usize> = self.accordion_ids(space, cx);
        order.extend(self.machine_row_ids());
        let (selected, anchor) = self.selection_in(space);
        let update =
            gentle_core::workspaces::select_tab(&order, &selected, anchor, id, platform, shift);
        self.set_selection(space, update.anchor.unwrap_or(id), update.selected);
        cx.notify();
        !update.activate
    }

    /// The selection, when `id` is one of two or more selected rows and one
    /// of them is under a machine; a selection of only tabs keeps the tab
    /// menu.
    fn picked(&self, id: usize) -> Option<Picked> {
        let selected = self.selected_ids();
        if selected.len() < 2 || !selected.contains(&id) {
            return None;
        }
        let rows = self.tab_list.machine_rows.borrow();
        if !rows.iter().any(|row| selected.contains(&row.id)) {
            return None;
        }
        let tabs: Vec<usize> = self
            .spaces
            .iter()
            .flat_map(|space| &space.tabs)
            .map(|tab| tab.id)
            .filter(|id| selected.contains(id))
            .collect();
        Some(Picked {
            rows: rows
                .iter()
                .filter(|row| selected.contains(&row.id) && !tabs.contains(&row.id))
                .map(|row| row.target.clone())
                .collect(),
            tabs,
        })
    }

    /// Right-click on row `id` of a selection that reaches under a machine:
    /// Pin and Close for all of it. False when it is not one.
    pub(super) fn open_rows_menu(
        &mut self,
        id: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(picked) = self.picked(id) else {
            return false;
        };
        let count = picked.tabs.len() + picked.rows.len();
        // A shell open nowhere is attached later, so it can't be pinned yet.
        let can_pin = !picked
            .rows
            .iter()
            .any(|row| matches!(row, MachineTarget::Shell { pane: None, .. }));
        let pin = !picked.rows.is_empty()
            || self
                .spaces
                .iter()
                .flat_map(|space| &space.tabs)
                .any(|tab| !tab.pinned && picked.tabs.contains(&tab.id));
        let weak = cx.entity().downgrade();
        self.open_owned_menu(
            "tab-menu",
            position,
            move |menu, _, cx| {
                let line = |key: &'static str| {
                    format!(
                        "{} {count} {}",
                        language::text(cx, key),
                        language::text(cx, "workspace.tabs.other")
                    )
                };
                let (pin_key, icon) = if pin {
                    ("workspace.tabs.pin_count.prefix", IconName::Pin)
                } else {
                    ("workspace.tabs.unpin_count.prefix", IconName::PinOff)
                };
                let (pinned, closed) = (picked.clone(), picked.clone());
                let (for_pin, for_close) = (weak.clone(), weak.clone());
                menu.item(
                    PopupMenuItem::new(line(pin_key))
                        .icon(Icon::new(icon))
                        .disabled(!can_pin)
                        .on_click(move |_, window, cx| {
                            let _ = for_pin
                                .update(cx, |this, cx| this.pin_rows(&pinned, pin, window, cx));
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new(line("workspace.tabs.close_count.prefix"))
                        .icon(Icon::new(IconName::X))
                        .on_click(move |_, window, cx| {
                            let _ = for_close
                                .update(cx, |this, cx| this.close_rows(&closed, window, cx));
                        }),
                )
            },
            window,
            cx,
        );
        true
    }

    /// Pin, or unpin, every picked row; one with no tab opens to be pinned.
    fn pin_rows(
        &mut self,
        picked: &Picked,
        pin: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let change: Vec<(usize, usize)> = self
            .spaces
            .iter()
            .enumerate()
            .flat_map(|(space, s)| s.tabs.iter().map(move |tab| (space, tab)))
            .filter(|(_, tab)| picked.tabs.contains(&tab.id) && tab.pinned != pin)
            .map(|(space, tab)| (space, tab.id))
            .collect();
        for (space, id) in change {
            self.toggle_tab_pin(space, id, cx);
        }
        for target in &picked.rows {
            let pinned = self
                .target_pane(target, cx)
                .and_then(|pane| self.pane_location(pane))
                .is_some_and(|(space, index)| self.spaces[space].tabs[index].pinned);
            if !pinned {
                self.open_then(target, SessionRowAction::Pin, window, cx);
            }
        }
    }

    /// Close every picked row, asking once while any of them is at work or
    /// has something unsaved.
    fn close_rows(&mut self, picked: &Picked, window: &mut Window, cx: &mut Context<Self>) {
        let leaves: Vec<PaneId> = self
            .spaces
            .iter()
            .flat_map(|space| &space.tabs)
            .filter(|tab| picked.tabs.contains(&tab.id) && tab.is_built())
            .flat_map(Tab::leaves)
            .collect();
        let unsaved = self.unsaved_titles(leaves.clone(), cx);
        let mut busy = self.busy_titles(leaves.clone(), cx);
        // Agents on another machine that a single close would ask about.
        for pane in leaves {
            let asks = self
                .pane_agent(pane, cx)
                .is_some_and(|agent| agent.read(cx).close_needs_asking(cx));
            let title = self.pane_title(pane);
            if asks && !busy.contains(&title) {
                busy.push(title);
            }
        }
        // And listed ones a single × would ask about.
        if choice(cx) != RemoteTabClose::End {
            busy.extend(picked.rows.iter().filter_map(|row| match row {
                MachineTarget::Session(at)
                    if at.machine != gentle_core::remote_machines::THIS_MACHINE
                        && session_working(at, cx) =>
                {
                    Some(SharedString::from(at.title.clone()))
                }
                _ => None,
            }));
        }
        if unsaved.is_empty() && busy.is_empty() {
            self.close_rows_now(picked, window, cx);
        } else {
            let picked = picked.clone();
            self.confirm_close(unsaved, busy, window, cx, move |this, window, cx| {
                this.close_rows_now(&picked, window, cx)
            });
        }
    }

    fn close_rows_now(&mut self, picked: &Picked, window: &mut Window, cx: &mut Context<Self>) {
        // The remembered answer; asked here once, it ends them.
        let answer = match choice(cx) {
            RemoteTabClose::Leave => RemoteTabClose::Leave,
            _ => RemoteTabClose::End,
        };
        for space in (0..self.spaces.len()).rev() {
            let tabs: Vec<(usize, usize)> = self.spaces[space]
                .tabs
                .iter()
                .enumerate()
                .filter(|(_, tab)| picked.tabs.contains(&tab.id))
                .map(|(index, tab)| (index, tab.id))
                .collect();
            if tabs.is_empty() {
                continue;
            }
            for &(index, _) in &tabs {
                self.settle_remote_close(space, index, answer, cx);
            }
            let ids: Vec<usize> = tabs.into_iter().map(|(_, id)| id).collect();
            self.close_tab_ids_now(space, &ids, window, cx);
        }
        for target in &picked.rows {
            match target {
                MachineTarget::Session(at) => {
                    if self.target_pane(target, cx).is_some() {
                        self.close_session_row(at.clone(), false, window, cx);
                    } else if answer == RemoteTabClose::End
                        || at.machine == gentle_core::remote_machines::THIS_MACHINE
                        || !session_working(at, cx)
                    {
                        end_listed(at, window, cx);
                    }
                }
                MachineTarget::Shell { .. } => self.end_shell(target, window, cx),
            }
        }
        self.clear_tab_selection(cx);
    }

    /// The pane showing what `target` names, if one does.
    pub(super) fn target_pane(&self, target: &MachineTarget, cx: &App) -> Option<PaneId> {
        match target {
            MachineTarget::Session(at) => self.remote_session_pane(&at.machine, &at.session, cx),
            MachineTarget::Shell { pane, .. } => *pane,
        }
    }

    // ── Order ─────────────────────────────────────────────────────────────

    /// Note the rows of `container` as drawn, so each can be moved.
    pub(super) fn place_rows(&self, machine: &str, container: &str, items: Vec<MachineItem>) {
        let mut places = self.tab_list.machine_places.borrow_mut();
        for (at, item) in items.iter().enumerate() {
            places.insert(
                row_id(machine, item),
                Place {
                    container: container.to_owned(),
                    items: items.clone(),
                    at,
                },
            );
        }
    }

    /// Where `machine`'s `item` sits, when its list can be reordered.
    pub(super) fn place_of(&self, machine: &str, item: &MachineItem) -> Option<Place> {
        self.tab_list
            .machine_places
            .borrow()
            .get(&row_id(machine, item))
            .cloned()
    }

    /// The row tab `id` draws under a machine.
    pub(super) fn machine_target(&self, id: usize) -> Option<MachineTarget> {
        self.tab_list
            .machine_rows
            .borrow()
            .iter()
            .find(|row| row.id == id)
            .map(|row| row.target.clone())
    }

    /// Move `machine`'s `item` to place `to` of its list, and keep that order.
    fn reorder_row(
        &mut self,
        machine: &str,
        item: &MachineItem,
        to: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(place) = self.place_of(machine, item) else {
            return;
        };
        let mut items = place.items;
        if to >= items.len() || to == place.at {
            return;
        }
        let moved = items.remove(place.at);
        items.insert(to, moved);
        self.machine_spaces
            .set_order(machine, &place.container, items);
        self.schedule_save(cx);
        cx.notify();
    }

    /// Move up (`direction` -1) or down (1) the row `target` names.
    pub(super) fn move_machine_row(
        &mut self,
        target: &MachineTarget,
        direction: isize,
        cx: &mut Context<Self>,
    ) {
        let (machine, item) = row_item(target);
        if let Some(to) = self
            .place_of(&machine, &item)
            .and_then(|place| place.at.checked_add_signed(direction))
        {
            self.reorder_row(&machine, &item, to, cx);
        }
    }

    /// `dragged`, a row of `machine`, dropped on `onto`: it takes that
    /// place when both are in one list.
    pub(super) fn drop_on_row(
        &mut self,
        machine: &str,
        dragged: &MachineItem,
        onto: &MachineItem,
        cx: &mut Context<Self>,
    ) {
        let (Some(from), Some(to)) = (
            self.place_of(machine, dragged),
            self.place_of(machine, onto),
        ) else {
            return;
        };
        if from.container == to.container && from.items.contains(onto) {
            self.reorder_row(machine, dragged, to.at, cx);
        }
    }

    /// The menu row of `target`, with the moves its list allows.
    pub(super) fn listed_row(&self, target: MachineTarget, working: bool) -> SessionRow {
        let (machine, item) = row_item(&target);
        let moves = self.place_of(&machine, &item).map(|place| place.moves());
        SessionRow::Listed(RemoteRow {
            target,
            working,
            moves,
        })
    }
}

/// Whether `at`'s agent is at work or waiting, as its machine lists it.
fn session_working(at: &SessionRef, cx: &App) -> bool {
    use gentle_core::remote_machines::Tone;
    crate::features::remote::get(cx)
        .and_then(|state| {
            let machine = state
                .machines()
                .iter()
                .find(|m| m.saved.fingerprint == at.machine)?;
            let info = machine.sessions.iter().find(|i| i.id == at.session)?;
            machine.status(info)
        })
        .is_some_and(|status| matches!(status.tone, Tone::Working | Tone::Waiting))
}
