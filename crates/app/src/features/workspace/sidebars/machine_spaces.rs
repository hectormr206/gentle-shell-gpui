//! Workspaces on another machine, added by hand under its row in Machines:
//! a folder there, drawn like a local workspace (its badge, name and count),
//! whose `+` opens a local workspace's menu acting on that machine and
//! folder, and under which that machine's sessions and shells running
//! inside it list (the innermost one, when they nest). They stay while they hold no
//! session and while the machine is away; removing one only forgets it
//! here, as does removing its machine.
//! Their right-click menu is a local workspace's, with what runs on that
//! machine ([`SpaceRow::entries`]); Badge… opens the local badge picker.
//! They reorder within their machine (Move up / Move down, or a drag).
//! One of the machine's sessions or shells dragged onto one of them lists
//! there, and dragged onto the machine, in the machine's own list: that
//! choice is saved and wins over the folder, and never changes where the
//! session or shell runs.

use super::super::badge::BadgeTarget;
use super::super::badge::{Mark, workspace_avatar};
use super::super::{AddMenu, AddMenuAction, SpaceMenuItem, SpaceRow, deferred_item};
use super::SpaceEntry;
use super::machines::ListedSession;
use super::parts::{INDENT, ROW};
use super::*;
use crate::features::explorer::{ExplorerEvent, ExplorerView};
use crate::features::remote::{
    self, MachineState, SavedMachine, SessionRef, StartTerminal, TerminalInfo,
};
use crate::features::terminal::INITIAL_GRID;
use crate::features::workspaces::{
    Badge, MachineItem, SavedMachineOrder, SavedMachinePin, SavedMachineWorkspace, unique_name,
};
use gentle_core::command_center::Site;
use gentle_core::paths;
use gentle_core::remote_machines::{self as machines, Pin, Placement};
use gentle_core::workspaces::reorder_workspaces;

/// What Machines lists of a machine: its sessions, its shells open in a
/// pane (and their titles), and those open in none.
#[derive(Clone, Default)]
pub(super) struct MachineList {
    pub sessions: Vec<ListedSession>,
    pub open: Vec<(PaneId, SharedString)>,
    pub detached: Vec<TerminalInfo>,
}

impl MachineList {
    /// The rows `found` matches: a session by its title or folder, a shell
    /// by its title, or by its folder or id while it has none.
    pub fn matching(mut self, found: impl Fn(&str) -> bool) -> Self {
        self.sessions
            .retain(|info| found(&info.title) || info.cwd.as_deref().is_some_and(&found));
        self.open.retain(|(_, title)| found(title));
        self.detached
            .retain(|info| found(&info.cwd) || found(&info.terminal));
        self
    }

    /// How many rows it lists.
    pub fn len(&self) -> usize {
        self.sessions.len() + self.open.len() + self.detached.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The workspaces on other machines, in their sidebar order, and the one
/// being renamed.
#[derive(Default)]
pub(in super::super) struct MachineSpaces {
    pub list: Vec<SavedMachineWorkspace>,
    /// Where the machines' sessions and shells were dragged.
    pub pins: Vec<SavedMachinePin>,
    pub orders: Vec<SavedMachineOrder>,
    /// The machines folded: only their own row shows.
    pub folded: std::collections::BTreeSet<String>,
    rename: Option<Rename>,
    /// Where each shell open here was last known to run, by its machine
    /// and id: the folder it was opened in until its machine lists it, then
    /// the one it last listed, kept while that list is gone (the machine
    /// away).
    opened_in: HashMap<(String, String), String>,
    /// The workspace (machine and root) whose `+` menu was opened last.
    add_menu: Option<(String, String)>,
}

/// The inline name field of a machine workspace being renamed.
struct Rename {
    machine: String,
    root: String,
    input: Entity<InputState>,
    _subscription: Subscription,
}

/// What picking a folder as a machine workspace did.
#[derive(Debug, PartialEq, Eq)]
pub(in super::super) enum Added {
    /// A new workspace, last among its machine's.
    New,
    /// The folder already was one there: unfolded, so it shows.
    Existing,
    /// Not an absolute folder (a literal `~`, a relative path): nothing.
    Refused,
}

/// The key of a machine workspace's `+` menu.
const ADD_MENU: &str = "machine-workspace-add-menu";

/// Dragged by a machine workspace's row: dropped on another of the same
/// machine, it moves there.
#[derive(Clone)]
struct MachineSpaceDrag {
    machine: String,
    root: String,
    name: SharedString,
}

/// Dragged by one of another machine's session or shell rows: dropped on
/// one of that machine's workspaces, or on the machine, it lists there.
#[derive(Clone)]
struct MachineItemDrag {
    machine: String,
    item: MachineItem,
    label: SharedString,
}

impl MachineSpaces {
    pub fn restored(
        list: Vec<SavedMachineWorkspace>,
        pins: Vec<SavedMachinePin>,
        orders: Vec<SavedMachineOrder>,
        folded: Vec<String>,
    ) -> Self {
        Self {
            list,
            pins,
            orders,
            folded: folded.into_iter().collect(),
            ..Self::default()
        }
    }

    /// Shell `id` of `machine` was opened in `cwd`; of the others, only
    /// those `alive` says still show are kept.
    pub fn opened(
        &mut self,
        machine: &str,
        id: &str,
        cwd: &str,
        alive: impl Fn(&str, &str) -> bool,
    ) {
        self.opened_in.retain(|(machine, id), _| alive(machine, id));
        self.opened_in
            .insert((machine.to_owned(), id.to_owned()), cwd.to_owned());
    }

    /// Shell `id` of `machine` was listed running in `cwd`: it lists there
    /// until its machine lists it elsewhere, even while that list is gone.
    pub fn listed_in(&mut self, machine: &str, id: &str, cwd: &str) {
        self.opened_in
            .insert((machine.to_owned(), id.to_owned()), cwd.to_owned());
    }

    /// Add `root` on `machine`, spelled as [`paths::absolute_folder`] does,
    /// named after its last folder ([`paths::folder_name`]) and unique
    /// among that machine's workspaces.
    pub fn add(&mut self, machine: &str, root: &str) -> Added {
        let Some(root) = paths::absolute_folder(root) else {
            return Added::Refused;
        };
        if let Some(index) = self.position(machine, &root) {
            self.list[index].sidebar_expanded = true;
            return Added::Existing;
        }
        let name = unique_name(self.names(machine, None), paths::folder_name(&root));
        self.list.push(SavedMachineWorkspace {
            machine: machine.to_owned(),
            name,
            root,
            sidebar_expanded: true,
            badge: Badge::default(),
        });
        Added::New
    }

    /// The workspace at `root` on `machine`.
    pub fn find(&self, machine: &str, root: &str) -> Option<&SavedMachineWorkspace> {
        Some(&self.list[self.position(machine, root)?])
    }

    /// Give the workspace at `root` on `machine` `badge`.
    pub fn set_badge(&mut self, machine: &str, root: &str, badge: Badge) -> bool {
        let Some(index) = self.position(machine, root) else {
            return false;
        };
        let changed = self.list[index].badge != badge;
        self.list[index].badge = badge;
        changed
    }

    /// Forget the workspaces, pins and fold of every machine `gone` says was
    /// forgotten.
    pub fn forget_machines(&mut self, gone: impl Fn(&str) -> bool) -> bool {
        let before = (
            self.list.len(),
            self.pins.len(),
            self.orders.len(),
            self.folded.len(),
        );
        self.list.retain(|space| !gone(&space.machine));
        self.pins.retain(|pin| !gone(&pin.machine));
        self.orders.retain(|order| !gone(&order.machine));
        self.folded.retain(|machine| !gone(machine));
        (
            self.list.len(),
            self.pins.len(),
            self.orders.len(),
            self.folded.len(),
        ) != before
    }

    /// The order given by hand to `machine`'s list `container`.
    pub fn order_of(&self, machine: &str, container: &str) -> &[MachineItem] {
        self.orders
            .iter()
            .find(|order| order.machine == machine && order.container == container)
            .map_or(&[], |order| order.items.as_slice())
    }

    /// Keep `items`, rows of `machine`'s list `container`, in this order.
    /// Rows of that list not among them keep theirs.
    pub fn set_order(&mut self, machine: &str, container: &str, items: Vec<MachineItem>) {
        match self
            .orders
            .iter_mut()
            .find(|order| order.machine == machine && order.container == container)
        {
            Some(order) => {
                order.items.retain(|item| !items.contains(item));
                order.items.extend(items);
            }
            None => self.orders.push(SavedMachineOrder {
                machine: machine.to_owned(),
                container: container.to_owned(),
                items,
            }),
        }
    }

    /// Pin `machine`'s `item` where it was dropped: `onto`, a row's machine
    /// and the root of its workspace there (none: the machine's own row).
    /// A row of another machine, or a root that isn't one of `machine`'s
    /// workspaces, pins nothing.
    pub fn pin(&mut self, machine: &str, item: MachineItem, onto: (&str, Option<&str>)) -> bool {
        let (onto_machine, root) = onto;
        if onto_machine != machine
            || root.is_some_and(|root| self.position(machine, root).is_none())
        {
            return false;
        }
        let root = root.map(str::to_owned);
        match self
            .pins
            .iter_mut()
            .find(|pin| pin.machine == machine && pin.item == item)
        {
            Some(pin) if pin.root == root => false,
            Some(pin) => {
                pin.root = root;
                true
            }
            None => {
                self.pins.push(SavedMachinePin {
                    machine: machine.to_owned(),
                    item,
                    root,
                });
                true
            }
        }
    }

    /// Where `machine`'s `item` was pinned among `spaces` (that machine's
    /// workspaces, in their order); none when it wasn't.
    pub fn pin_of(
        &self,
        machine: &str,
        item: &MachineItem,
        spaces: &[SavedMachineWorkspace],
    ) -> Option<Pin> {
        let pin = self
            .pins
            .iter()
            .find(|pin| pin.machine == machine && pin.item == *item)?;
        match &pin.root {
            None => Some(Pin::Machine),
            Some(root) => spaces
                .iter()
                .position(|space| space.root == *root)
                .map(Pin::Workspace),
        }
    }

    /// Forget `machine`'s pins of rows it no longer lists: of its sessions
    /// while `sessions` (the ids it lists) is known, of its shells while
    /// `terminals` is. A list not known (disconnected, not listed yet)
    /// forgets none.
    pub fn prune(
        &mut self,
        machine: &str,
        sessions: Option<&[&str]>,
        terminals: Option<&[&str]>,
    ) -> bool {
        let listed = |item: &MachineItem| {
            let (listed, id) = match item {
                MachineItem::Session(id) => (sessions, id),
                MachineItem::Terminal(id) => (terminals, id),
            };
            listed.is_none_or(|listed| listed.contains(&id.as_str()))
        };
        let before = self.pins.len();
        self.pins
            .retain(|pin| pin.machine != machine || listed(&pin.item));
        let mut changed = self.pins.len() != before;
        for order in self.orders.iter_mut().filter(|o| o.machine == machine) {
            let before = order.items.len();
            order.items.retain(listed);
            changed |= order.items.len() != before;
        }
        self.orders.retain(|order| !order.items.is_empty());
        changed
    }

    /// One of `machine`'s workspaces is named so that `found` matches it.
    pub fn named_on(&self, machine: &str, found: impl Fn(&str) -> bool) -> bool {
        self.list
            .iter()
            .any(|space| space.machine == machine && found(&space.name))
    }

    /// Where the workspace at `root` sits among `machine`'s, and how many
    /// that machine has.
    fn place(&self, machine: &str, root: &str) -> Option<(usize, usize)> {
        let roots: Vec<&str> = self
            .list
            .iter()
            .filter(|space| space.machine == machine)
            .map(|space| space.root.as_str())
            .collect();
        Some((roots.iter().position(|at| *at == root)?, roots.len()))
    }

    /// Move the workspace at `root` on `machine` one place up (or down,
    /// `down`) among that machine's; at either end, nothing.
    pub fn step(&mut self, machine: &str, root: &str, down: bool) -> bool {
        let Some((at, count)) = self.place(machine, root) else {
            return false;
        };
        match (down, at) {
            (false, 0) => false,
            (true, at) if at + 1 >= count => false,
            (false, at) => self.reorder(machine, at, at - 1),
            (true, at) => self.reorder(machine, at, at + 1),
        }
    }

    /// Move the workspace at `root` on `machine` to where `onto` (a row's
    /// machine and root) sits there; a row of another machine moves
    /// nothing, even one whose root this machine also has.
    pub fn move_onto(&mut self, machine: &str, root: &str, onto: (&str, &str)) -> bool {
        let (onto_machine, onto) = onto;
        if onto_machine != machine {
            return false;
        }
        match (self.place(machine, root), self.place(machine, onto)) {
            (Some((from, _)), Some((to, _))) => self.reorder(machine, from, to),
            _ => false,
        }
    }

    /// `machine`'s workspaces reordered, `from` to `to` among them
    /// ([`reorder_workspaces`]), in the places the list gives them: the
    /// other machines' stay where they are.
    fn reorder(&mut self, machine: &str, from: usize, to: usize) -> bool {
        if from == to {
            return false;
        }
        let slots: Vec<usize> = (0..self.list.len())
            .filter(|&index| self.list[index].machine == machine)
            .collect();
        let spaces: Vec<SavedMachineWorkspace> = slots
            .iter()
            .map(|&index| self.list[index].clone())
            .collect();
        for (slot, old) in slots.iter().zip(reorder_workspaces(slots.len(), from, to)) {
            self.list[*slot] = spaces[old].clone();
        }
        true
    }

    /// Forget the workspace at `root` on `machine`, and the pins under it;
    /// its folder and sessions stay as they are.
    pub fn remove(&mut self, machine: &str, root: &str) -> bool {
        let before = self.list.len();
        self.list
            .retain(|space| !(space.machine == machine && space.root == root));
        self.pins
            .retain(|pin| !(pin.machine == machine && pin.root.as_deref() == Some(root)));
        self.list.len() != before
    }

    /// Call the workspace at `root` on `machine` `name`, kept unique among
    /// that machine's others. An empty name changes nothing.
    pub fn rename(&mut self, machine: &str, root: &str, name: &str) -> bool {
        let name = name.trim();
        let Some(index) = self.position(machine, root) else {
            return false;
        };
        if name.is_empty() || self.list[index].name == name {
            return false;
        }
        let name = unique_name(self.names(machine, Some(index)), name);
        self.list[index].name = name;
        true
    }

    fn position(&self, machine: &str, root: &str) -> Option<usize> {
        self.list
            .iter()
            .position(|space| space.machine == machine && space.root == root)
    }

    /// The names of `machine`'s workspaces but the one at `except`.
    fn names<'a>(
        &'a self,
        machine: &'a str,
        except: Option<usize>,
    ) -> impl Iterator<Item = &'a str> + Clone + 'a {
        self.list
            .iter()
            .enumerate()
            .filter(move |(index, space)| space.machine == machine && Some(*index) != except)
            .map(|(_, space)| space.name.as_str())
    }
}

/// The machine whose key is `fingerprint`, while it is in the list.
fn listed_machine<'a>(fingerprint: &str, cx: &'a App) -> Option<&'a remote::Machine> {
    remote::get(cx)?
        .machines()
        .iter()
        .find(|entry| entry.saved.fingerprint == fingerprint)
}

impl Workspace {
    /// The "Add workspace…" item of a connected machine's `+` menu: pick a
    /// folder there.
    pub(super) fn add_machine_space_item(
        weak: WeakEntity<Self>,
        machine: String,
        name: String,
        cx: &App,
    ) -> PopupMenuItem {
        let label = language::text(cx, "workspace.machines.add_workspace");
        let detail =
            language::text(cx, "workspace.machines.add_workspace_detail").replace("{}", &name);
        PopupMenuItem::element(move |_, _| {
            super::super::view::menu_row(IconName::FolderPlus, label.clone(), detail.clone(), None)
        })
        .on_click(move |_, window, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.pick_machine_space(machine.clone(), name.clone(), window, cx)
            });
        })
    }

    /// The explorer on `machine`, to pick a folder there as a workspace.
    fn pick_machine_space(
        &mut self,
        machine: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view =
            cx.new(|cx| ExplorerView::remote(machine.clone(), name, None, window, cx).picking());
        let subscription = cx.subscribe_in(
            &view,
            window,
            move |this, _, event: &ExplorerEvent, window, cx| match event {
                ExplorerEvent::Pick(picked) => {
                    this.close_overlay(window, cx);
                    let root = crate::features::explorer::remote_path(picked);
                    this.picked_machine_space(&machine, &root, window, cx);
                }
                ExplorerEvent::Close => this.close_overlay(window, cx),
                _ => {}
            },
        );
        self.show_overlay(Overlay::Explorer(view), subscription, window, cx);
    }

    /// Add `root` on `machine` as a workspace, once: picked again, the one
    /// there unfolds.
    pub(super) fn add_machine_space(
        &mut self,
        machine: &str,
        root: &str,
        cx: &mut Context<Self>,
    ) -> Added {
        let added = self.machine_spaces.add(machine, root);
        if added != Added::Refused {
            // Its machine unfolds too, so it shows.
            self.machine_spaces.folded.remove(machine);
            self.schedule_save(cx);
            cx.notify();
        }
        added
    }

    /// A folder picked on `machine` as a workspace: a new one starts an
    /// agent there, as opening a folder as a workspace here does; one
    /// already added only unfolds.
    pub(in super::super) fn picked_machine_space(
        &mut self,
        machine: &str,
        root: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.add_machine_space(machine, root, cx) != Added::New {
            return;
        }
        let Some(root) = self
            .machine_spaces
            .list
            .iter()
            .rev()
            .find(|space| space.machine == machine)
            .map(|space| space.root.clone())
        else {
            return;
        };
        start_agent(machine, &root, window, cx);
    }

    /// Follow Remote access: machines removed from the list, to forget their
    /// workspaces, one found to be this computer, and the agents the servers list as failed.
    pub(in super::super) fn follow_machines(cx: &mut Context<Self>) -> Subscription {
        cx.observe_global::<remote::Remote>(|this, cx| {
            this.forget_removed_machine_spaces(cx);
            // Found to be this computer, it isn't there to be selected.
            if (this.selected_machine.as_deref())
                .is_some_and(|machine| remote::is_this_computer(machine, cx))
            {
                this.selected_machine = None;
                cx.notify();
            }
            this.sync_marks(cx);
        })
    }

    /// Forget the workspaces and pins of the machines forgotten from the
    /// list, here or in an earlier run cut short before it saved without
    /// them (`Workspace::new` asks at start); those of one merely
    /// disconnected, or not read yet, stay. Pins of rows a machine no longer
    /// lists go once it lists them ([`MachineSpaces::prune`]); a shell open
    /// in a pane counts as listed.
    pub(in super::super) fn forget_removed_machine_spaces(&mut self, cx: &mut Context<Self>) {
        let Some(state) = remote::get(cx) else {
            return;
        };
        let mut changed = self
            .machine_spaces
            .forget_machines(|machine| state.forgot_machine(machine));
        let folded = self.remote_closed.len();
        self.remote_closed.retain(|key| {
            let machine = key.split('\u{1}').next().unwrap_or_default();
            !state.forgot_machine(machine)
        });
        changed |= folded != self.remote_closed.len();
        let open: Vec<(&str, &str)> = self
            .panes
            .values()
            .filter_map(|entry| entry.terminal_view()?.read(cx).relay_terminal())
            .collect();
        // Where each open shell was last listed, for while its machine's
        // list is gone.
        for machine in state.machines() {
            let fingerprint = machine.saved.fingerprint.as_str();
            for info in machine.terminals.iter().flatten() {
                let shown = open
                    .iter()
                    .any(|(owner, id)| *owner == fingerprint && *id == info.terminal);
                if shown && !info.cwd.is_empty() {
                    self.machine_spaces
                        .listed_in(fingerprint, &info.terminal, &info.cwd);
                }
            }
        }
        if !self.machine_spaces.pins.is_empty() || !self.machine_spaces.orders.is_empty() {
            for machine in state.machines() {
                let fingerprint = machine.saved.fingerprint.as_str();
                // A session closed with undo is hidden, not gone: it may
                // come back, and its pin with it.
                let sessions: Option<Vec<&str>> = machine.sessions_known().then(|| {
                    machine
                        .sessions
                        .iter()
                        .map(|info| info.id.as_str())
                        .chain(machine.closed_sessions())
                        .collect()
                });
                // Like its sessions: only a list from this connection, never
                // one kept while it is away or before it lists again.
                let terminals: Option<Vec<&str>> = machine
                    .terminals
                    .as_ref()
                    .filter(|_| machine.sessions_known())
                    .map(|listed| {
                        let shown = open.iter().filter(|(owner, _)| *owner == fingerprint);
                        listed
                            .iter()
                            .map(|info| info.terminal.as_str())
                            .chain(shown.map(|(_, id)| *id))
                            .collect()
                    });
                changed |= self.machine_spaces.prune(
                    fingerprint,
                    sessions.as_deref(),
                    terminals.as_deref(),
                );
            }
        }
        if changed {
            self.schedule_save(cx);
            cx.notify();
        }
    }

    /// Move the workspace at `root` on `machine` one place up or down.
    fn step_machine_space(
        &mut self,
        machine: &str,
        root: &str,
        down: bool,
        cx: &mut Context<Self>,
    ) {
        if self.machine_spaces.step(machine, root, down) {
            self.schedule_save(cx);
            cx.notify();
        }
    }

    /// A machine workspace dropped on another of the same machine's rows.
    fn drop_machine_space(
        &mut self,
        drag: &MachineSpaceDrag,
        onto: (&str, &str),
        cx: &mut Context<Self>,
    ) {
        if self
            .machine_spaces
            .move_onto(&drag.machine, &drag.root, onto)
        {
            self.schedule_save(cx);
            cx.notify();
        }
    }

    /// One of another machine's sessions or shells dropped on `onto`: a
    /// row's machine and the root of its workspace there (none: the
    /// machine's own row).
    fn drop_machine_item(
        &mut self,
        drag: &MachineItemDrag,
        onto: (&str, Option<&str>),
        cx: &mut Context<Self>,
    ) {
        if self
            .machine_spaces
            .pin(&drag.machine, drag.item.clone(), onto)
        {
            self.schedule_save(cx);
            cx.notify();
        }
    }

    /// `row`, `machine`'s row of `item`, taking another row of its list
    /// dropped on it: that one takes its place.
    pub(super) fn machine_row_drop(
        row: Stateful<Div>,
        machine: &str,
        item: MachineItem,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let over = machine.to_owned();
        let machine = over.clone();
        row.drag_over::<MachineItemDrag>(move |style, drag, _, _| {
            if drag.machine == over {
                style.bg(ui::petal().opacity(0.18))
            } else {
                style
            }
        })
        .on_drop(cx.listener(move |this, drag: &MachineItemDrag, _, cx| {
            if drag.machine == machine {
                this.drop_on_row(&machine, &drag.item, &item, cx);
            }
        }))
    }

    /// `sessions` of `machine`'s list `container` in the order given by
    /// hand; unless searching, which shows only some, each can be moved.
    pub(super) fn ordered_sessions(
        &self,
        machine: &str,
        container: &str,
        sessions: Vec<ListedSession>,
        searching: bool,
    ) -> Vec<ListedSession> {
        let item = |session: &ListedSession| MachineItem::Session(session.id.clone());
        let order = self.machine_spaces.order_of(machine, container);
        let sessions = machines::manual_order(sessions, item, order);
        if !searching {
            self.place_rows(machine, container, sessions.iter().map(item).collect());
        }
        sessions
    }

    /// The shells of `machine`'s list `container`, those open here and those
    /// open nowhere, each in the order given by hand.
    fn ordered_shells(
        &self,
        machine: &str,
        container: &str,
        open: Vec<(PaneId, SharedString)>,
        detached: Vec<TerminalInfo>,
        searching: bool,
        cx: &App,
    ) -> (Vec<(PaneId, SharedString)>, Vec<TerminalInfo>) {
        let order = self.machine_spaces.order_of(machine, container);
        let open_item = |(pane, _): &(PaneId, SharedString)| {
            MachineItem::Terminal(
                self.relay_terminal(*pane, cx)
                    .and_then(|(_, terminal)| Some(terminal.relay_terminal()?.1.to_owned()))
                    .unwrap_or_default(),
            )
        };
        let detached_item = |info: &TerminalInfo| MachineItem::Terminal(info.terminal.clone());
        let open = machines::manual_order(open, open_item, order);
        let detached = machines::manual_order(detached, detached_item, order);
        if !searching {
            self.place_rows(machine, container, open.iter().map(open_item).collect());
            self.place_rows(
                machine,
                container,
                detached.iter().map(detached_item).collect(),
            );
        }
        (open, detached)
    }

    /// `row`, `machine`'s session or shell `item` titled `label`, dragged
    /// onto one of that machine's workspaces or onto the machine, to list
    /// it there.
    pub(super) fn drag_machine_item(
        row: Stateful<Div>,
        machine: String,
        item: MachineItem,
        label: impl Into<SharedString>,
    ) -> Stateful<Div> {
        let drag = MachineItemDrag {
            machine,
            item,
            label: label.into(),
        };
        row.on_drag(drag, |drag, _, _, cx| {
            cx.new(|_| DragChip(drag.label.clone()))
        })
    }

    /// `row`, `machine`'s own row or (`root`) one of its workspaces', taking
    /// that machine's dragged sessions and shells: highlighted while one is
    /// over it, listing it there once dropped. Another machine's aren't
    /// taken.
    pub(super) fn machine_item_drop(
        row: Stateful<Div>,
        machine: &str,
        root: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let over = machine.to_owned();
        let (machine, root) = (machine.to_owned(), root.map(str::to_owned));
        row.drag_over::<MachineItemDrag>(move |style, drag, _, _| {
            if drag.machine == over {
                style.bg(ui::petal().opacity(0.18))
            } else {
                style
            }
        })
        .on_drop(cx.listener(move |this, drag: &MachineItemDrag, _, cx| {
            this.drop_machine_item(drag, (&machine, root.as_deref()), cx)
        }))
    }

    fn remove_machine_space(&mut self, machine: &str, root: &str, cx: &mut Context<Self>) {
        if self.machine_spaces.remove(machine, root) {
            self.schedule_save(cx);
            cx.notify();
        }
    }

    /// Fold `machines`, or unfold them.
    pub(super) fn fold_machines(
        &mut self,
        machines: &[String],
        fold: bool,
        cx: &mut Context<Self>,
    ) {
        for machine in machines {
            if fold {
                self.machine_spaces.folded.insert(machine.clone());
            } else {
                self.machine_spaces.folded.remove(machine);
            }
        }
        self.schedule_save(cx);
        cx.notify();
    }

    fn toggle_machine_space(&mut self, machine: &str, root: &str, cx: &mut Context<Self>) {
        if let Some(index) = self.machine_spaces.position(machine, root) {
            let space = &mut self.machine_spaces.list[index];
            space.sidebar_expanded = !space.sidebar_expanded;
            self.schedule_save(cx);
            cx.notify();
        }
    }

    /// Under machine `saved` (row `ix`), its workspaces, each with what of
    /// `listing` (sessions and shells) runs inside its folder, and what
    /// none holds, for the machine's own list. While searching (`query`,
    /// and the machine's name doesn't match: `!machine_found`), a workspace
    /// whose name matches shows with all it holds, another with its rows
    /// that match, if any does; the machine's own list keeps those too.
    pub(super) fn machine_space_rows(
        &self,
        ix: usize,
        saved: &SavedMachine,
        connection: &MachineState,
        listing: MachineList,
        (query, machine_found): (&str, bool),
        cx: &mut Context<Self>,
    ) -> (Vec<AnyElement>, MachineList) {
        let spaces: Vec<SavedMachineWorkspace> = self
            .machine_spaces
            .list
            .iter()
            .filter(|space| space.machine == saved.fingerprint)
            .cloned()
            .collect();
        let found =
            |text: &str| query.is_empty() || machine_found || text.to_lowercase().contains(query);
        if spaces.is_empty() {
            return (Vec::new(), listing.matching(found));
        }
        let machine = saved.fingerprint.as_str();
        let placed = self.place_in_machine_spaces(machine, &spaces, &listing.sessions, cx);
        let (open_placed, detached_placed) =
            self.place_shells_in_machine_spaces(machine, &spaces, &listing, cx);
        let mut nested: Vec<MachineList> = std::iter::repeat_with(MachineList::default)
            .take(spaces.len())
            .collect();
        let mut flat = MachineList::default();
        for (session, placement) in listing.sessions.into_iter().zip(placed) {
            match placement {
                Placement::Workspace(index) => nested[index].sessions.push(session),
                _ => flat.sessions.push(session),
            }
        }
        for (shell, placement) in listing.open.into_iter().zip(open_placed) {
            match placement {
                Placement::Workspace(index) => nested[index].open.push(shell),
                _ => flat.open.push(shell),
            }
        }
        for (shell, placement) in listing.detached.into_iter().zip(detached_placed) {
            match placement {
                Placement::Workspace(index) => nested[index].detached.push(shell),
                _ => flat.detached.push(shell),
            }
        }
        let connected = *connection == MachineState::Connected;
        let known = listed_machine(machine, cx).is_some_and(|entry| entry.inventory_known());
        let rows = spaces
            .into_iter()
            .zip(nested)
            .enumerate()
            .filter_map(|(w, (space, inside))| {
                let inside = if found(&space.name) {
                    inside
                } else {
                    Some(inside.matching(found)).filter(|inside| !inside.is_empty())?
                };
                // While searching, a workspace shows what matches in it,
                // folded or not; its saved fold comes back after.
                let open = space.sidebar_expanded || !query.is_empty();
                // Empty for real: a search may only be hiding its rows, and
                // a machine that's away, or hasn't listed all it runs yet,
                // can't tell.
                let bare = known && machine_found && inside.is_empty();
                let state = (connected, open, bare);
                Some(self.machine_space_row(ix, w, saved, space, inside, state, cx))
            })
            .collect();
        (rows, flat.matching(found))
    }

    /// What `machine`'s section lists its session `info` under: the workspace
    /// that has it, else its folder; `None` when its server didn't say where
    /// it runs.
    pub(in super::super) fn machine_session_place(
        &self,
        machine: &remote::Machine,
        info: &pi_rpc::remote::relay::SessionInfo,
        cx: &App,
    ) -> Option<Site> {
        let owner = machine.saved.fingerprint.as_str();
        let list = self.machine_spaces.list.iter();
        let spaces: Vec<_> = list
            .filter(|space| space.machine == owner)
            .cloned()
            .collect();
        let session = ListedSession {
            id: info.id.clone(),
            title: info.title.clone(),
            status: None,
            cwd: info.cwd.clone(),
        };
        match self.place_in_machine_spaces(owner, &spaces, &[session], cx)[..] {
            [Placement::Workspace(index)] => {
                let SavedMachineWorkspace { root, name, .. } = &spaces[index];
                Some(Site::folder(format!("space:{root}"), name.clone(), root))
            }
            _ => machines::group_by_folder(vec![(info.cwd.clone(), ())], machine.ignore_case())
                .0
                .pop()
                .map(|group| {
                    let machines::Folder { path, key, name } = group.folder;
                    Site::folder(format!("folder:{key}"), name, &path)
                }),
        }
    }

    /// Where each of `machine`'s `sessions` lists among its workspaces
    /// `spaces`: under the innermost one whose folder holds the session's.
    /// Folders compare as that machine's file system does
    /// (`Machine::ignore_case`), never as this computer's.
    fn place_in_machine_spaces(
        &self,
        machine: &str,
        spaces: &[SavedMachineWorkspace],
        sessions: &[ListedSession],
        cx: &App,
    ) -> Vec<Placement> {
        let sessions: Vec<(&str, Option<&str>)> = sessions
            .iter()
            .map(|session| (session.id.as_str(), session.cwd.as_deref()))
            .collect();
        let roots: Vec<&str> = spaces.iter().map(|space| space.root.as_str()).collect();
        // None counts as held by a tab: another machine's sessions list
        // under it whether a tab shows them or not (their row says which).
        let held_by_tabs: &[&str] = &[];
        let ignore_case = listed_machine(machine, cx).is_some_and(|entry| entry.ignore_case());
        let placed = machines::place_sessions(&sessions, held_by_tabs, &roots, ignore_case);
        // One dragged somewhere lists there instead.
        let pins: Vec<Option<Pin>> = sessions
            .iter()
            .map(|(id, _)| {
                let item = MachineItem::Session((*id).to_owned());
                self.machine_spaces.pin_of(machine, &item, spaces)
            })
            .collect();
        machines::pin_placements(placed, &pins)
    }

    /// Where each of `machine`'s shells in `listing` lists among its
    /// workspaces `spaces`, as its sessions do: those open in a pane, then
    /// those open in none. A shell runs where its machine last listed it
    /// (after a `cd` too); one opened here and not listed yet, where it
    /// was opened. One dragged somewhere lists there instead.
    fn place_shells_in_machine_spaces(
        &self,
        machine: &str,
        spaces: &[SavedMachineWorkspace],
        listing: &MachineList,
        cx: &App,
    ) -> (Vec<Placement>, Vec<Placement>) {
        let listed = listed_machine(machine, cx);
        let ignore_case = listed.is_some_and(|entry| entry.ignore_case());
        let listed_cwd = |id: &str| {
            listed?
                .terminals
                .as_ref()?
                .iter()
                .find(|info| info.terminal == id && !info.cwd.is_empty())
                .map(|info| info.cwd.as_str())
        };
        let open_ids: Vec<Option<&str>> = listing
            .open
            .iter()
            .map(|(pane, _)| {
                self.panes
                    .get(pane)
                    .and_then(|entry| entry.terminal_view())
                    .and_then(|view| Some(view.read(cx).relay_terminal()?.1))
            })
            .collect();
        let open: Vec<(&str, Option<&str>)> = open_ids
            .iter()
            .map(|id| {
                let cwd = id.and_then(|id| {
                    listed_cwd(id).or_else(|| {
                        let key = (machine.to_owned(), id.to_owned());
                        self.machine_spaces.opened_in.get(&key).map(String::as_str)
                    })
                });
                ("", cwd)
            })
            .collect();
        let detached: Vec<(&str, Option<&str>)> = listing
            .detached
            .iter()
            .map(|info| ("", Some(info.cwd.as_str()).filter(|cwd| !cwd.is_empty())))
            .collect();
        let roots: Vec<&str> = spaces.iter().map(|space| space.root.as_str()).collect();
        let place = |shells: &[(&str, Option<&str>)], ids: &[Option<&str>]| {
            let placed = machines::place_sessions(shells, &[], &roots, ignore_case);
            let pins: Vec<Option<Pin>> = ids
                .iter()
                .map(|id| {
                    let item = MachineItem::Terminal((*id)?.to_owned());
                    self.machine_spaces.pin_of(machine, &item, spaces)
                })
                .collect();
            machines::pin_placements(placed, &pins)
        };
        let detached_ids: Vec<Option<&str>> = listing
            .detached
            .iter()
            .map(|info| Some(info.terminal.as_str()))
            .collect();
        (place(&open, &open_ids), place(&detached, &detached_ids))
    }

    /// A machine workspace as a 26 px row, like a local one's: chevron,
    /// badge, name and count (its sessions and shells, as a local one
    /// counts its agent and terminal tabs), while folded its sessions' most
    /// urgent state, and while its machine is connected a `+` that opens its menu
    /// ([`Self::open_machine_space_add_menu`]). A click folds it; a right
    /// click opens its menu ([`SpaceRow::entries`]). Its sessions, then its shells,
    /// follow, unless folded (`open`); with none (`bare`), a line says so.
    #[allow(clippy::too_many_arguments)]
    fn machine_space_row(
        &self,
        ix: usize,
        w: usize,
        saved: &SavedMachine,
        space: SavedMachineWorkspace,
        inside: MachineList,
        (connected, open, bare): (bool, bool, bool),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let renaming = self
            .machine_spaces
            .rename
            .as_ref()
            .is_some_and(|rename| rename.machine == space.machine && rename.root == space.root);
        let tip: SharedString = format!("{} · {}", space.name, space.root).into();
        let fold_label =
            language::text(cx, "workspace.machines.toggle_sessions").replace("{}", &space.name);
        let tone = machines::folder_tone(
            inside
                .sessions
                .iter()
                .filter_map(|session| session.status.as_ref().map(|status| status.tone)),
        );
        // Folded, its sessions' most urgent state stays visible on the row.
        let tone = tone.filter(|_| !open);
        let indicator = super::tone_status(tone, cx.reduce_motion());
        let (machine, root) = (space.machine.clone(), space.root.clone());
        let container = format!("w:{root}");
        // What a local workspace's header dot says, of the rows under it.
        let dot = {
            let tones = || inside.sessions.iter().filter_map(|s| s.status.as_ref());
            let shells = || {
                inside
                    .open
                    .iter()
                    .filter_map(|(pane, _)| self.panes.get(pane))
            };
            SpaceEntry {
                index: 0,
                name: SharedString::default(),
                mark: Mark::machine(&space),
                current: false,
                activity: crate::features::palette::Activity {
                    working: tones()
                        .filter(|s| s.tone == machines::Tone::Working)
                        .count()
                        + shells().filter(|pane| pane.running).count(),
                    needs_you: tones()
                        .filter(|s| s.tone == machines::Tone::Waiting)
                        .count()
                        + shells().filter(|pane| pane.needs_you).count(),
                    // As on its row: over a quiet or sleeping one only.
                    done: inside
                        .sessions
                        .iter()
                        .filter(|s| {
                            matches!(
                                s.status.as_ref().map(|status| status.tone),
                                None | Some(machines::Tone::Asleep | machines::Tone::Quiet)
                            ) && self.finished_unseen(self.remote_session_pane(
                                &space.machine,
                                &s.id,
                                cx,
                            ))
                        })
                        .count(),
                },
                tabs: 0,
            }
            .dot(cx)
        };
        let row = h_flex()
            .id(SharedString::from(format!("machine-workspace-{ix}-{w}")))
            .role(Role::Button)
            .aria_label(fold_label)
            .aria_description(super::folder_description(&space.root, tone, cx))
            .aria_expanded(open)
            .debug_selector(move || format!("machine-workspace-{ix}-{w}"))
            .flex_none()
            .w_full()
            .h(rems(ROW / 16.))
            .pl(rems(4. / 16.))
            .pr_2()
            .gap_1p5()
            .rounded_md()
            .cursor_pointer()
            .hover(|d| d.bg(ui::surface_hover()))
            .when(!self.popups_open(), |d| {
                d.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            })
            .when(!renaming, |d| {
                let (machine, root) = (machine.clone(), root.clone());
                d.on_click(cx.listener(move |this, _, _, cx| {
                    // A search shows it open whatever its fold, kept for after.
                    if !this.searching(cx) {
                        this.toggle_machine_space(&machine, &root, cx)
                    }
                }))
            })
            .on_mouse_down(MouseButton::Right, {
                let (machine, root) = (machine.clone(), root.clone());
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_machine_space_menu(&machine, &root, event.position, window, cx);
                })
            })
            .child(
                h_flex().flex_none().h(rems(ROW / 16.)).px_1().child(
                    Icon::new(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .xsmall()
                    .text_color(ui::faint()),
                ),
            )
            // A local workspace's badge: the one chosen, else initials and
            // a color from its name.
            .child(
                workspace_avatar(&Mark::machine(&space))
                    .debug_selector(move || format!("machine-workspace-badge-{ix}-{w}")),
            )
            .map(|d| {
                if renaming {
                    d.child(self.machine_space_rename_input(cx))
                } else {
                    d.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(rems(ui::SIDEBAR_TEXT_SIZE / 16.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ui::muted())
                            .child(space.name.clone()),
                    )
                }
            })
            // Folded, the upstream indicator below says it; the dot covers what
            // it doesn't: an unfolded workspace, and its shells.
            .when_some(dot.filter(|_| indicator.is_none()), |d, (color, _)| {
                d.child(
                    div()
                        .debug_selector(move || format!("machine-workspace-dot-{ix}-{w}"))
                        .size(rems(6. / 16.))
                        .flex_none()
                        .rounded_full()
                        .bg(color),
                )
            })
            .children(indicator.map(|indicator| {
                indicator.debug_selector(move || format!("machine-workspace-status-{ix}-{w}"))
            }))
            .child(
                div()
                    .flex_none()
                    .font_family(ui::mono())
                    .text_size(ui::code_rems(ui::SIDEBAR_METADATA_SIZE))
                    .text_color(ui::faint())
                    .child(inside.len().to_string()),
            )
            .when(connected, |d| {
                let id = format!("machine-workspace-new-session-{ix}-{w}");
                d.child(self.machine_plus(id, &machine, &root, None, cx))
            })
            .on_drag(
                MachineSpaceDrag {
                    machine: machine.clone(),
                    root: root.clone(),
                    name: space.name.clone().into(),
                },
                |drag, _, _, cx| cx.new(|_| DragChip(drag.name.clone())),
            )
            .drag_over::<MachineSpaceDrag>({
                let machine = machine.clone();
                move |style, drag, _, _| {
                    if drag.machine == machine {
                        style.bg(ui::petal().opacity(0.18))
                    } else {
                        style
                    }
                }
            })
            .map(|d| Self::machine_item_drop(d, &machine, Some(&root), cx))
            .on_drop({
                let drop_machine = machine.clone();
                cx.listener(move |this, drag: &MachineSpaceDrag, _, cx| {
                    this.drop_machine_space(drag, (&drop_machine, &root), cx);
                })
            })
            .test_support();
        let mut guide = Self::indent_guide();
        if open {
            if bare {
                guide = guide.child(
                    Self::quiet_row(
                        language::text(cx, "workspace.sidebar.no_sessions"),
                        INDENT - 14.,
                    )
                    .debug_selector(move || format!("machine-workspace-no-sessions-{ix}-{w}")),
                );
            }
            let MachineList {
                sessions,
                open: open_shells,
                detached,
            } = inside;
            let searching = self.searching(cx);
            let sessions =
                self.ordered_sessions(&saved.fingerprint, &container, sessions, searching);
            let (open_shells, detached) = self.ordered_shells(
                &saved.fingerprint,
                &container,
                open_shells,
                detached,
                searching,
                cx,
            );
            for (n, session) in sessions.into_iter().enumerate() {
                let at = session.at(saved);
                guide = guide.child(self.remote_session_row(
                    format!("{ix}-w{w}-{n}"),
                    at,
                    session.status,
                    None,
                    cx,
                ));
            }
            let mut shells: Vec<AnyElement> = Vec::new();
            for (pane, title) in open_shells {
                shells.push(self.open_terminal_row(pane, title, cx).into_any_element());
            }
            for info in detached {
                let row = self.detached_terminal_row(&saved.fingerprint, info, cx);
                shells.push(row.into_any_element());
            }
            for (n, shell) in shells.into_iter().enumerate() {
                guide = guide.child(
                    div()
                        .debug_selector(move || format!("machine-workspace-terminal-{ix}-{w}-{n}"))
                        .child(shell),
                );
            }
        }
        v_flex().gap_px().child(row).child(guide).into_any_element()
    }

    /// The `+` at the end of a machine workspace's row, or of a folder's
    /// (`among`: the ids of the sessions the folder lists): a click opens its
    /// menu ([`Self::open_machine_space_add_menu`]). `id` names it for tests.
    pub(super) fn machine_plus(
        &self,
        id: String,
        machine: &str,
        root: &str,
        among: Option<Vec<String>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let new_label = language::text(cx, "workspace.sidebar.new_agent_or_terminal");
        let tip = new_label.clone();
        let menu_open = self.menu_open(ADD_MENU)
            && self.machine_spaces.add_menu.as_ref()
                == Some(&(machine.to_owned(), root.to_owned()));
        let (machine, root) = (machine.to_owned(), root.to_owned());
        let selector = id.clone();
        h_flex()
            .id(SharedString::from(id))
            .role(Role::Button)
            .aria_label(new_label)
            .aria_expanded(menu_open)
            .debug_selector(move || selector.clone())
            .flex_none()
            .size(rems(22. / 16.))
            .justify_center()
            .rounded_md()
            .cursor_pointer()
            .hover(|d| d.bg(ui::surface_hover()))
            .when(!self.popups_open(), |d| {
                d.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            })
            // As a local workspace's +: the menu opens on the
            // mouse down; a screen reader's click presses it.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_machine_space_add_menu(
                        &machine,
                        &root,
                        among.as_deref(),
                        event.position,
                        window,
                        cx,
                    );
                }),
            )
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(Icon::new(IconName::Plus).xsmall().text_color(ui::muted()))
            .test_support()
            .into_any_element()
    }

    /// The `+` menu of the machine workspace at `root` on `machine`, a
    /// local workspace's: New agent starts a session in its folder there;
    /// New terminal, offered while the machine offers terminals, opens one
    /// there in that folder; Continue last session attaches to the latest
    /// session listed under it (`among`: the one of those ids, for a folder
    /// no workspace holds), and is greyed while none is.
    fn open_machine_space_add_menu(
        &mut self,
        machine: &str,
        root: &str,
        among: Option<&[String]>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let can_terminal = remote::get(cx).is_some_and(|state| {
            state
                .machines()
                .iter()
                .any(|entry| entry.saved.fingerprint == machine && entry.supports_terminals())
        });
        let (agent_at, terminal_at) = (
            (machine.to_owned(), root.to_owned()),
            (machine.to_owned(), root.to_owned()),
        );
        let agent: AddMenuAction =
            Rc::new(move |_, window, cx| start_agent(&agent_at.0, &agent_at.1, window, cx));
        let terminal = can_terminal.then(|| -> AddMenuAction {
            Rc::new(move |this, window, cx| {
                let (rows, cols) = INITIAL_GRID;
                let cwd = terminal_at.1.clone();
                let start = StartTerminal::Open { cwd, rows, cols };
                this.open_relay_terminal(&terminal_at.0, start, None, window, cx);
            })
        });
        let resume = self
            .last_machine_space_session(machine, root, among, cx)
            .map(|at| -> AddMenuAction {
                let open = remote::OpenSession(at);
                Rc::new(move |this, window, cx| this.on_open_remote_session(&open, window, cx))
            });
        let actions = AddMenu {
            agent,
            terminal,
            resume,
        };
        self.open_add_menu(ADD_MENU, position, actions, window, cx);
        self.machine_spaces.add_menu = Some((machine.to_owned(), root.to_owned()));
    }

    /// Of `machine`'s sessions listed under its workspace at `root`, the
    /// one whose activity began last; without times, the last listed. For a
    /// folder no workspace holds, of the sessions `among` names instead.
    fn last_machine_space_session(
        &self,
        machine: &str,
        root: &str,
        among: Option<&[String]>,
        cx: &App,
    ) -> Option<SessionRef> {
        let entry = remote::get(cx)?
            .machines()
            .iter()
            .find(|entry| entry.saved.fingerprint == machine)?;
        let held: Vec<bool> = match among {
            Some(ids) => entry
                .sessions
                .iter()
                .map(|info| ids.contains(&info.id))
                .collect(),
            None => {
                let spaces: Vec<SavedMachineWorkspace> = self
                    .machine_spaces
                    .list
                    .iter()
                    .filter(|space| space.machine == machine)
                    .cloned()
                    .collect();
                let here =
                    Placement::Workspace(spaces.iter().position(|space| space.root == root)?);
                let sessions: Vec<ListedSession> = entry
                    .sessions
                    .iter()
                    .map(|info| ListedSession {
                        id: info.id.clone(),
                        title: info.title.clone(),
                        status: None,
                        cwd: info.cwd.clone(),
                    })
                    .collect();
                let placed = self.place_in_machine_spaces(machine, &spaces, &sessions, cx);
                placed
                    .into_iter()
                    .map(|placement| placement == here)
                    .collect()
            }
        };
        let (_, info) = entry
            .sessions
            .iter()
            .zip(held)
            .filter(|(_, held)| *held)
            .map(|(info, _)| info)
            .enumerate()
            .max_by_key(|(n, info)| (info.since, *n))?;
        Some(SessionRef {
            machine: machine.to_owned(),
            machine_name: entry.saved.name.clone(),
            session: info.id.clone(),
            title: info.title.clone(),
        })
    }

    /// The right-click menu of the machine workspace at `root` on
    /// `machine` ([`SpaceRow::entries`]), with a local workspace's labels and
    /// icons. New agent tab and New terminal tab start one on that machine
    /// in its folder; New workspace picks a folder there. While the machine
    /// is away those are greyed, as are Move up / Move down at either end.
    /// Delete only forgets it here, at once: it loses nothing on the
    /// machine, so it asks nothing (a local one's closes its tabs, and
    /// asks).
    fn open_machine_space_menu(
        &mut self,
        machine: &str,
        root: &str,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.entity().downgrade();
        let listed = remote::get(cx).and_then(|state| {
            state
                .machines()
                .iter()
                .find(|entry| entry.saved.fingerprint == machine)
                .map(|entry| {
                    let connected = entry.state == MachineState::Connected;
                    (
                        entry.saved.name.clone(),
                        connected,
                        entry.supports_terminals(),
                    )
                })
        });
        let (name, connected, terminals) = listed.unwrap_or_default();
        let (can_up, can_down) = self
            .machine_spaces
            .place(machine, root)
            .map_or((false, false), |(at, count)| (at > 0, at + 1 < count));
        let (machine, root) = (machine.to_owned(), root.to_owned());
        let action = move |item: SpaceMenuItem| -> Option<AddMenuAction> {
            let (machine, root, name) = (machine.clone(), root.clone(), name.clone());
            let action: AddMenuAction = match item {
                SpaceMenuItem::Rename => Rc::new(move |this, window, cx| {
                    this.start_machine_space_rename(&machine, &root, window, cx)
                }),
                SpaceMenuItem::Badge => Rc::new(move |this, window, cx| {
                    let target = BadgeTarget::Machine {
                        machine: machine.clone(),
                        root: root.clone(),
                    };
                    this.open_badge_picker(target, position, window, cx)
                }),
                SpaceMenuItem::MoveUp | SpaceMenuItem::MoveDown => {
                    let down = item == SpaceMenuItem::MoveDown;
                    Rc::new(move |this, _, cx| this.step_machine_space(&machine, &root, down, cx))
                }
                SpaceMenuItem::Delete => {
                    Rc::new(move |this, _, cx| this.remove_machine_space(&machine, &root, cx))
                }
                SpaceMenuItem::NewAgentTab => {
                    Rc::new(move |_, window, cx| start_agent(&machine, &root, window, cx))
                }
                SpaceMenuItem::NewTerminalTab => Rc::new(move |this, window, cx| {
                    let (rows, cols) = INITIAL_GRID;
                    let start = StartTerminal::Open {
                        cwd: root.clone(),
                        rows,
                        cols,
                    };
                    this.open_relay_terminal(&machine, start, None, window, cx);
                }),
                SpaceMenuItem::NewWorkspace => Rc::new(move |this, window, cx| {
                    this.pick_machine_space(machine.clone(), name.clone(), window, cx)
                }),
                // Not offered on a machine workspace.
                SpaceMenuItem::ProjectGroup
                | SpaceMenuItem::NewCanvasTab
                | SpaceMenuItem::NewTowerTab => return None,
            };
            Some(action)
        };
        self.open_owned_menu(
            "machine-workspace-menu",
            position,
            move |mut menu, window, cx| {
                menu = menu.min_w(rems(220. / 16.).to_pixels(window.rem_size()));
                let row = SpaceRow::Machine {
                    terminals,
                    connected,
                    can_up,
                    can_down,
                };
                for entry in row.entries() {
                    menu = match entry {
                        None => menu.separator(),
                        Some((item, enabled)) => {
                            let action = enabled.then(|| action(item)).flatten();
                            menu.item(deferred_item(item.item(cx), &weak, action))
                        }
                    };
                }
                menu
            },
            window,
            cx,
        );
    }

    fn start_machine_space_rename(
        &mut self,
        machine: &str,
        root: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.machine_spaces.position(machine, root) else {
            return;
        };
        self.finish_machine_space_rename(false, window, cx);
        let name = self.machine_spaces.list[index].name.clone();
        let len = name.len();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    this.finish_machine_space_rename(true, window, cx)
                }
                _ => {}
            },
        );
        input.update(cx, |state, cx| {
            state.focus(window, cx);
            state.set_selected_range(0..len, cx);
        });
        self.machine_spaces.rename = Some(Rename {
            machine: machine.to_owned(),
            root: root.to_owned(),
            input,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn cancel_machine_space_rename(
        &mut self,
        _: &Escape,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_machine_space_rename(false, window, cx);
    }

    /// Close the name field; with `commit`, a non-empty name applies.
    fn finish_machine_space_rename(
        &mut self,
        commit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(rename) = self.machine_spaces.rename.take() else {
            return;
        };
        let focused = rename.input.focus_handle(cx).is_focused(window);
        let name = rename.input.read(cx).value().to_string();
        cx.notify();
        if focused {
            self.focus_active(window, cx);
        }
        if commit
            && self
                .machine_spaces
                .rename(&rename.machine, &rename.root, &name)
        {
            self.schedule_save(cx);
        }
    }

    fn machine_space_rename_input(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(rename) = self.machine_spaces.rename.as_ref() else {
            return div().into_any_element();
        };
        div()
            .flex_1()
            .min_w_0()
            .h(rems(20. / 16.))
            .px_1()
            .rounded_md()
            .bg(ui::well())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_action(cx.listener(Self::cancel_machine_space_rename))
            .child(Input::new(&rename.input).appearance(false).xsmall())
            .into_any_element()
    }
}

/// Start an agent in `folder` on `machine`, warning why not.
fn start_agent(machine: &str, folder: &str, window: &mut Window, cx: &mut App) {
    if let Err(why) = remote::open_session(machine, folder, cx) {
        let why = open_failure(machine, why, cx);
        window.push_notification(Notification::warning(why), cx);
    }
}

/// What a warning says when an agent can't be started on `machine` for
/// `why`: a machine not connected now in the interface's language; what
/// its relay said, as it said it.
fn open_failure(machine: &str, why: String, cx: &App) -> String {
    if why != remote::NOT_CONNECTED {
        return why;
    }
    let name = remote::get(cx)
        .and_then(|state| {
            state
                .machines()
                .iter()
                .find(|entry| entry.saved.fingerprint == machine)
        })
        .map_or_else(|| machine.to_owned(), |entry| entry.saved.name.clone());
    language::text(cx, "workspace.machines.not_connected").replace("{}", &name)
}

#[cfg(test)]
mod list_tests {
    use super::{Added, MachineItem, MachineSpaces, Pin};

    fn roots(spaces: &MachineSpaces) -> Vec<(&str, &str)> {
        spaces
            .list
            .iter()
            .map(|s| (s.machine.as_str(), s.root.as_str()))
            .collect()
    }

    /// A folder is named after its last folder, unique on its machine (not
    /// across machines); the same folder twice on one machine adds nothing.
    #[test]
    fn adding_names_after_the_folder_and_keeps_each_folder_once() {
        let mut spaces = MachineSpaces::default();
        assert_eq!(spaces.add("wsl", "/home/me/code/app"), Added::New);
        assert_eq!(spaces.add("wsl", "/srv/app/"), Added::New);
        assert_eq!(spaces.add("wsl", "/home/me/code/app/"), Added::Existing);
        assert_eq!(spaces.add("box", "/home/me/code/app"), Added::New);
        assert_eq!(spaces.add("box", "  "), Added::Refused);
        let listed: Vec<_> = spaces
            .list
            .iter()
            .map(|s| (s.machine.as_str(), s.name.as_str(), s.root.as_str()))
            .collect();
        assert_eq!(
            listed,
            [
                ("wsl", "app", "/home/me/code/app"),
                ("wsl", "app 2", "/srv/app"),
                ("box", "app", "/home/me/code/app"),
            ]
        );
        // The root folder itself keeps its slash.
        assert_eq!(spaces.add("wsl", "/"), Added::New);
        assert_eq!(spaces.list[3].root, "/");
        assert!(spaces.list.iter().all(|s| s.sidebar_expanded));
    }

    /// Renaming keeps names unique on the machine and ignores an empty
    /// name; removing forgets only that workspace.
    #[test]
    fn renaming_stays_unique_and_removing_forgets_only_that_one() {
        let mut spaces = MachineSpaces::default();
        spaces.add("wsl", "/a/app");
        spaces.add("wsl", "/a/site");
        spaces.add("box", "/a/web");
        assert!(spaces.rename("wsl", "/a/site", "web"));
        assert!(spaces.rename("wsl", "/a/app", "web"));
        assert!(!spaces.rename("wsl", "/a/app", "  "));
        assert!(!spaces.rename("wsl", "/a/missing", "x"));
        let names: Vec<_> = spaces.list.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["web 2", "web", "web"]);
        assert!(spaces.remove("wsl", "/a/app"));
        assert!(!spaces.remove("wsl", "/a/app"));
        let left: Vec<_> = spaces.list.iter().map(|s| s.root.as_str()).collect();
        assert_eq!(left, ["/a/site", "/a/web"]);
    }

    /// The same folder on two machines is two workspaces: removing one
    /// leaves the other.
    #[test]
    fn removing_one_machine_leaves_the_same_folder_on_another() {
        let mut spaces = MachineSpaces::default();
        spaces.add("wsl", "/srv/app");
        spaces.add("box", "/srv/app");
        assert!(spaces.remove("wsl", "/srv/app"));
        let left: Vec<_> = spaces
            .list
            .iter()
            .map(|s| (s.machine.as_str(), s.root.as_str()))
            .collect();
        assert_eq!(left, [("box", "/srv/app")]);
    }

    /// The root folder is named after itself, not left nameless.
    #[test]
    fn the_root_folder_is_named_after_itself() {
        let mut spaces = MachineSpaces::default();
        spaces.add("wsl", "/");
        spaces.add("win", r"C:\");
        let named: Vec<_> = spaces
            .list
            .iter()
            .map(|s| (s.name.as_str(), s.root.as_str()))
            .collect();
        assert_eq!(named, [("/", "/"), ("C:", "C:/")]);
    }

    /// A Windows server's folder is kept with forward slashes and named
    /// after its last folder; spelled with either slash it is one folder.
    #[test]
    fn a_windows_folder_is_kept_with_forward_slashes() {
        let mut spaces = MachineSpaces::default();
        spaces.add("win", r"C:\work\app");
        spaces.add("win", "C:/work/app/");
        spaces.add("win", r"C:\work\app\");
        let named: Vec<_> = spaces
            .list
            .iter()
            .map(|s| (s.name.as_str(), s.root.as_str()))
            .collect();
        assert_eq!(named, [("app", "C:/work/app")]);
    }

    /// A folder that isn't absolute (a literal `~`, a relative path) adds
    /// no workspace.
    #[test]
    fn a_folder_that_isnt_absolute_adds_nothing() {
        let mut spaces = MachineSpaces::default();
        for picked in ["~", "~/app", "app", ""] {
            assert_eq!(spaces.add("wsl", picked), Added::Refused, "{picked}");
        }
        assert!(spaces.list.is_empty());
    }

    /// Removing a machine forgets its workspaces and no other machine's.
    #[test]
    fn forgetting_a_machine_drops_only_its_workspaces() {
        let mut spaces = MachineSpaces::default();
        spaces.add("wsl", "/srv/app");
        spaces.add("box", "/srv/app");
        spaces.add("wsl", "/srv/web");
        assert!(spaces.forget_machines(|machine| machine == "wsl"));
        assert!(!spaces.forget_machines(|machine| machine == "wsl"));
        assert_eq!(roots(&spaces), [("box", "/srv/app")]);
    }

    /// Move up / Move down step within the workspace's machine, skipping
    /// the other machines' and stopping at either end; those stay put.
    #[test]
    fn stepping_moves_within_its_machine() {
        let mut spaces = MachineSpaces::default();
        for (machine, root) in [("wsl", "/a"), ("box", "/x"), ("wsl", "/b"), ("wsl", "/c")] {
            spaces.add(machine, root);
        }
        assert!(spaces.step("wsl", "/c", false));
        assert_eq!(
            roots(&spaces),
            [("wsl", "/a"), ("box", "/x"), ("wsl", "/c"), ("wsl", "/b")]
        );
        assert!(spaces.step("wsl", "/a", true));
        assert_eq!(
            roots(&spaces),
            [("wsl", "/c"), ("box", "/x"), ("wsl", "/a"), ("wsl", "/b")]
        );
        assert!(!spaces.step("wsl", "/c", false));
        assert!(!spaces.step("wsl", "/b", true));
        assert!(!spaces.step("box", "/x", true));
        assert!(!spaces.step("wsl", "/missing", true));
    }

    /// Dropped on another of its machine's, a workspace takes its place;
    /// on one of another machine's, or on itself, nothing moves.
    #[test]
    fn dropping_moves_onto_its_machines_workspace_only() {
        let mut spaces = MachineSpaces::default();
        for (machine, root) in [("wsl", "/a"), ("box", "/x"), ("wsl", "/b"), ("wsl", "/c")] {
            spaces.add(machine, root);
        }
        assert!(spaces.move_onto("wsl", "/a", ("wsl", "/c")));
        assert_eq!(
            roots(&spaces),
            [("wsl", "/b"), ("box", "/x"), ("wsl", "/c"), ("wsl", "/a")]
        );
        assert!(!spaces.move_onto("wsl", "/a", ("box", "/x")));
        assert!(!spaces.move_onto("wsl", "/a", ("wsl", "/a")));
        // Another machine's row with a root this machine also has moves
        // nothing either.
        spaces.add("box", "/b");
        assert!(!spaces.move_onto("wsl", "/a", ("box", "/b")));
        assert_eq!(spaces.list[3].name, "a");
    }

    fn terminal(id: &str) -> MachineItem {
        MachineItem::Terminal(id.into())
    }

    fn session(id: &str) -> MachineItem {
        MachineItem::Session(id.into())
    }

    /// The pins as (machine, item, root).
    fn pins(spaces: &MachineSpaces) -> Vec<(&str, &MachineItem, Option<&str>)> {
        spaces
            .pins
            .iter()
            .map(|pin| (pin.machine.as_str(), &pin.item, pin.root.as_deref()))
            .collect()
    }

    /// Dropped on one of its machine's workspaces, a row is pinned there;
    /// dropped on its machine, pinned to its own list; dropped again, the
    /// pin moves. A workspace pin wins over the row's folder.
    #[test]
    fn a_saved_order_drops_ended_rows_and_a_forgotten_machines() {
        let mut spaces = MachineSpaces::default();
        spaces.set_order("box", "f:/a", vec![session("b"), session("gone")]);
        spaces.set_order("box", "w:/a", vec![terminal("t")]);
        spaces.set_order("other", "f:/a", vec![session("b")]);
        // Unknown lists forget nothing.
        assert!(!spaces.prune("box", None, None));
        assert!(spaces.prune("box", Some(&["b"]), Some(&[])));
        assert_eq!(spaces.order_of("box", "f:/a"), [session("b")]);
        assert!(spaces.order_of("box", "w:/a").is_empty());
        assert!(spaces.forget_machines(|machine| machine == "other"));
        assert!(spaces.order_of("other", "f:/a").is_empty());
    }

    #[test]
    fn dropping_a_row_pins_it_where_it_was_dropped() {
        let mut spaces = MachineSpaces::default();
        spaces.add("wsl", "/srv/app");
        spaces.add("wsl", "/srv/web");
        assert!(spaces.pin("wsl", terminal("t1"), ("wsl", Some("/srv/app"))));
        assert!(spaces.pin("wsl", session("s1"), ("wsl", Some("/srv/web"))));
        // The same drop again changes nothing.
        assert!(!spaces.pin("wsl", terminal("t1"), ("wsl", Some("/srv/app"))));
        assert!(spaces.pin("wsl", session("s1"), ("wsl", None)));
        assert_eq!(
            pins(&spaces),
            [
                ("wsl", &terminal("t1"), Some("/srv/app")),
                ("wsl", &session("s1"), None),
            ]
        );
        let list = spaces.list.clone();
        assert_eq!(
            spaces.pin_of("wsl", &terminal("t1"), &list),
            Some(Pin::Workspace(0))
        );
        assert_eq!(
            spaces.pin_of("wsl", &session("s1"), &list),
            Some(Pin::Machine)
        );
        assert_eq!(spaces.pin_of("wsl", &terminal("t2"), &list), None);
        // The same id on another machine isn't pinned.
        assert_eq!(spaces.pin_of("box", &terminal("t1"), &list), None);
    }

    /// A row dropped on another machine's workspace or row, or on a folder
    /// that isn't one of its machine's workspaces, is pinned nowhere.
    #[test]
    fn dropping_on_another_machine_pins_nothing() {
        let mut spaces = MachineSpaces::default();
        spaces.add("wsl", "/srv/app");
        spaces.add("box", "/srv/app");
        assert!(!spaces.pin("wsl", terminal("t1"), ("box", Some("/srv/app"))));
        assert!(!spaces.pin("wsl", terminal("t1"), ("box", None)));
        assert!(!spaces.pin("wsl", terminal("t1"), ("wsl", Some("/srv/missing"))));
        assert!(spaces.pins.is_empty());
    }

    /// Pins of rows the machine no longer lists go once its list is known,
    /// each kind by its own list; while a list isn't known, they stay.
    #[test]
    fn pruning_drops_only_rows_a_known_list_lacks() {
        let mut spaces = MachineSpaces::default();
        spaces.add("wsl", "/srv/app");
        spaces.add("box", "/srv/app");
        spaces.pin("wsl", terminal("t1"), ("wsl", Some("/srv/app")));
        spaces.pin("wsl", terminal("gone"), ("wsl", None));
        spaces.pin("wsl", session("s1"), ("wsl", Some("/srv/app")));
        spaces.pin("box", session("s9"), ("box", Some("/srv/app")));
        // Not listed yet (disconnected): nothing goes.
        assert!(!spaces.prune("wsl", None, None));
        assert_eq!(spaces.pins.len(), 4);
        // Its sessions known, its shells not: only shells stay as they are.
        assert!(spaces.prune("wsl", Some(&[]), None));
        assert!(!spaces.prune("wsl", Some(&[]), None));
        assert_eq!(spaces.pins.len(), 3);
        assert!(spaces.prune("wsl", None, Some(&["t1"])));
        assert_eq!(
            pins(&spaces),
            [
                ("wsl", &terminal("t1"), Some("/srv/app")),
                ("box", &session("s9"), Some("/srv/app")),
            ]
        );
    }

    /// Removing a workspace drops the pins under it, and only those;
    /// removing a machine drops all of its pins.
    #[test]
    fn removing_a_workspace_or_machine_drops_its_pins() {
        let mut spaces = MachineSpaces::default();
        spaces.add("wsl", "/srv/app");
        spaces.add("wsl", "/srv/web");
        spaces.add("box", "/srv/app");
        spaces.pin("wsl", terminal("t1"), ("wsl", Some("/srv/app")));
        spaces.pin("wsl", session("s1"), ("wsl", Some("/srv/web")));
        spaces.pin("wsl", session("s2"), ("wsl", None));
        spaces.pin("box", session("s9"), ("box", Some("/srv/app")));
        assert!(spaces.remove("wsl", "/srv/app"));
        assert_eq!(
            pins(&spaces),
            [
                ("wsl", &session("s1"), Some("/srv/web")),
                ("wsl", &session("s2"), None),
                ("box", &session("s9"), Some("/srv/app")),
            ]
        );
        assert!(spaces.forget_machines(|machine| machine == "wsl"));
        assert_eq!(pins(&spaces), [("box", &session("s9"), Some("/srv/app"))]);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use gpui_kit::{TestAppContext, VisualTestContext};
    use pi_rpc::remote::relay::SessionInfo;

    use super::super::super::render::tests::drawn_workspace;
    use super::super::super::{Space, TabLayout, Workspace};
    use super::super::machines::launcher_tests::{next_record, redraw_until, relay_pair};
    use super::{SavedMachine, remote};
    use gentle_core::remote_machines::SshAddress;
    use gpui_kit::Entity;
    use pi_rpc::remote::Connection;

    /// Remote access's files for a test, removed after.
    struct Scratch(std::path::PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn listed(id: &str, cwd: Option<&str>) -> SessionInfo {
        SessionInfo {
            cwd: cwd.map(str::to_string),
            ..SessionInfo::named(id, id)
        }
    }

    type Served = (
        Entity<Workspace>,
        VisualTestContext,
        SavedMachine,
        Scratch,
        std::sync::mpsc::Receiver<serde_json::Value>,
    );

    /// A vertical sidebar with machine `box` connected and listing
    /// `sessions`; what `box` is sent arrives on the receiver.
    fn served(cx: &mut TestAppContext, name: &str, sessions: Vec<SessionInfo>) -> Served {
        served_with(cx, name, sessions, false)
    }

    /// [`served`], `box` offering terminals or not.
    fn served_with(
        cx: &mut TestAppContext,
        name: &str,
        sessions: Vec<SessionInfo>,
        terminals: bool,
    ) -> Served {
        let offers: &[&str] = if terminals {
            &["terminalSessions"]
        } else {
            &[]
        };
        served_offering(cx, name, sessions, offers)
    }

    /// [`served`], `box`'s `hello` saying `true` for each of `offers`.
    fn served_offering(
        cx: &mut TestAppContext,
        name: &str,
        sessions: Vec<SessionInfo>,
        offers: &[&str],
    ) -> Served {
        let mut hello = pi_rpc::remote::plain::hello();
        for offer in offers {
            hello[*offer] = true.into();
        }
        served_greeting(cx, name, sessions, hello)
    }

    /// [`served`], `box`'s server greeting with `hello`.
    fn served_greeting(
        cx: &mut TestAppContext,
        name: &str,
        sessions: Vec<SessionInfo>,
        hello: serde_json::Value,
    ) -> Served {
        use std::io::BufRead as _;

        let scratch = Scratch(std::env::temp_dir().join(format!(
            "gentle-machine-spaces-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        )));
        std::fs::create_dir_all(&scratch.0).unwrap();
        let (workspace, mut cx) =
            drawn_workspace(cx, Space::new("app".into(), scratch.0.clone()), 1280., 1.);
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let connection =
            pi_rpc::remote::Connection::plain(pi_rpc::remote::Stream::Unix(ours), "box".into())
                .unwrap();
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(theirs).lines() {
                let Ok(line) = line else { break };
                if let Ok(message) = serde_json::from_str(&line) {
                    let _ = sent.send(message);
                }
            }
        });
        let saved = SavedMachine::over_ssh(&SshAddress::parse("ssh://me@box").unwrap());
        let (store, dir) = (scratch.0.join("settings.json"), scratch.0.join("remote"));
        cx.update(|_, cx| {
            remote::load(Some(store), Some(dir), false, cx);
            remote::serve_machine(saved.clone(), connection, &hello, sessions, cx);
            workspace.update(cx, |ws, cx| ws.set_tab_layout(TabLayout::Vertical, cx));
        });
        (workspace, cx, saved, scratch, received)
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    /// The next message of type `kind` `box` is sent, and those before it.
    fn sent(
        received: &std::sync::mpsc::Receiver<serde_json::Value>,
        kind: &str,
    ) -> (serde_json::Value, Vec<serde_json::Value>) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut before = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let message = received
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("no {kind} was sent"));
            if message["type"] == kind {
                return (message, before);
            }
            before.push(message);
        }
    }

    /// What `box` was sent before now: a `browse` of a marker is sent last
    /// on the same connection, and everything up to it is read, so nothing
    /// sent before is still on its way.
    fn sent_until_now(
        machine: &str,
        received: &std::sync::mpsc::Receiver<serde_json::Value>,
        cx: &mut VisualTestContext,
    ) -> Vec<serde_json::Value> {
        let marker = "/sent-until-now";
        cx.update(|_, cx| remote::browse(machine, marker, cx))
            .unwrap();
        let mut before = Vec::new();
        loop {
            let (message, earlier) = sent(received, "browse");
            before.extend(earlier);
            if message["path"] == marker {
                return before;
            }
            before.push(message);
        }
    }

    /// Click the `+` of `box`'s first workspace: its menu opens, and these
    /// `keys` pick in it.
    fn pick_from_plus(workspace: &Entity<Workspace>, keys: &str, cx: &mut VisualTestContext) {
        pick_from_plus_at(workspace, "machine-workspace-new-session-0-0", keys, cx);
    }

    /// [`pick_from_plus`], of the `+` that `selector` names.
    fn pick_from_plus_at(
        workspace: &Entity<Workspace>,
        selector: &'static str,
        keys: &str,
        cx: &mut VisualTestContext,
    ) {
        draw(cx);
        let plus = cx.debug_bounds(selector).unwrap().center();
        cx.simulate_click(plus, gpui_kit::Modifiers::none());
        draw(cx);
        assert!(
            workspace.read_with(cx, |ws, _| ws.popups_open()),
            "the + opened no menu"
        );
        cx.simulate_keystrokes(keys);
        draw(cx);
        assert!(!workspace.read_with(cx, |ws, _| ws.popups_open()));
    }

    fn started(id: &str, cwd: &str, since: u64) -> SessionInfo {
        SessionInfo {
            since: Some(since),
            ..listed(id, Some(cwd))
        }
    }

    /// Picking a new folder as a machine workspace starts an agent there,
    /// as opening a folder as a workspace here does; picking one already
    /// added only unfolds it.
    #[gpui_kit::test]
    fn picking_a_new_folder_starts_an_agent_in_it(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, received) =
            served_with(cx, "pick", Vec::new(), false);
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.picked_machine_space(&saved.fingerprint, "/srv/app", window, cx)
            })
        });
        let (open, _) = sent(&received, "open");
        assert_eq!(open["cwd"], "/srv/app");
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.picked_machine_space(&saved.fingerprint, "/srv/app/", window, cx)
            })
        });
        draw(&mut cx);
        assert!(
            sent_until_now(&saved.fingerprint, &received, &mut cx)
                .iter()
                .all(|message| message["type"] != "open"),
            "picking an added folder started another agent"
        );
        assert_eq!(
            workspace.read_with(&cx, |ws, _| ws.machine_spaces.list.len()),
            1
        );
    }

    /// A folder picked in a machine's picker is stored as that machine
    /// spells it: a Unix folder named `a\b` stays `/srv/a\b` (a backslash
    /// is part of a name there) and the agent starts in it; a Windows
    /// server's `C:\work\app` is `C:/work/app`, as its roots always are.
    #[gpui_kit::test]
    fn a_picked_folder_is_stored_as_its_machine_spells_it(cx: &mut TestAppContext) {
        use crate::features::explorer::ExplorerEvent;

        let (workspace, mut cx, saved, _scratch, received) =
            served_with(cx, "pick-format", Vec::new(), false);
        for (picked, root) in [(r"/srv/a\b", r"/srv/a\b"), (r"C:\work\app", "C:/work/app")] {
            let machine = saved.fingerprint.clone();
            cx.update(|window, cx| {
                workspace.update(cx, |ws, cx| {
                    ws.pick_machine_space(machine, "box".into(), window, cx)
                })
            });
            let view = workspace.read_with(&cx, |ws, _| match &ws.overlay {
                Some((super::super::super::Overlay::Explorer(view), _)) => view.clone(),
                _ => panic!("the picker isn't shown"),
            });
            view.update(&mut cx, |_, cx| {
                cx.emit(ExplorerEvent::Pick(std::path::PathBuf::from(picked)))
            });
            let (open, _) = sent(&received, "open");
            assert_eq!(open["cwd"], root);
            let stored = workspace.read_with(&cx, |ws, _| {
                ws.machine_spaces
                    .list
                    .last()
                    .map(|space| space.root.clone())
            });
            assert_eq!(stored.as_deref(), Some(root));
        }
    }

    /// A picked folder named with a trailing space is the workspace's root
    /// and the agent starts in it, the space kept; only its name, a label,
    /// is trimmed as every workspace name is.
    #[gpui_kit::test]
    fn a_picked_folder_keeps_its_trailing_space(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, received) =
            served_with(cx, "pick-space", Vec::new(), false);
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.picked_machine_space(&saved.fingerprint, "/srv/app ", window, cx)
            })
        });
        let (open, _) = sent(&received, "open");
        assert_eq!(open["cwd"], "/srv/app ");
        let space = workspace.read_with(&cx, |ws, _| ws.machine_spaces.list[0].clone());
        assert_eq!(
            (space.root.as_str(), space.name.as_str()),
            ("/srv/app ", "app")
        );
    }

    /// The `+` of a machine workspace opens the local one's menu: New
    /// agent (a session in its folder there), New terminal while its
    /// machine offers terminals, and Continue last session.
    #[gpui_kit::test]
    fn the_plus_opens_new_agent_new_terminal_and_continue(cx: &mut TestAppContext) {
        let sessions = vec![listed("inside", Some("/srv/app/src"))];
        let (workspace, mut cx, saved, _scratch, received) =
            served_with(cx, "menu", sessions, true);
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx)
            })
        });
        // First: New agent.
        pick_from_plus(&workspace, "down enter", &mut cx);
        let (open, _) = sent(&received, "open");
        assert_eq!(open["cwd"], "/srv/app");
        // Third, after New terminal: Continue last session.
        pick_from_plus(&workspace, "down down down enter", &mut cx);
        let (attach, before) = sent(&received, "attach");
        assert_eq!(attach["session"], "inside");
        assert!(before.iter().all(|message| message["type"] != "open"));
    }

    /// Continue last session attaches to the session listed under the
    /// workspace whose activity began last: not one of a workspace nested
    /// in it, nor one outside it. Without terminals, New terminal isn't
    /// offered.
    #[gpui_kit::test]
    fn continue_last_session_attaches_to_the_latest_inside(cx: &mut TestAppContext) {
        let sessions = vec![
            started("older", "/srv/app/a", 10),
            started("newer", "/srv/app/b", 20),
            started("nested", "/srv/app/web/ui", 40),
            started("outside", "/srv/other", 30),
        ];
        let (workspace, mut cx, saved, _scratch, received) = served(cx, "continue", sessions);
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx);
                ws.add_machine_space(&saved.fingerprint, "/srv/app/web", cx);
            })
        });
        pick_from_plus(&workspace, "down down enter", &mut cx);
        let (attach, _) = sent(&received, "attach");
        assert_eq!(attach["session"], "newer");
    }

    /// With no session inside the workspace, Continue last session can't
    /// be picked: the last item that can is New agent.
    #[gpui_kit::test]
    fn continue_last_session_is_unavailable_with_none_inside(cx: &mut TestAppContext) {
        let sessions = vec![listed("outside", Some("/srv/other"))];
        let (workspace, mut cx, saved, _scratch, received) = served(cx, "none", sessions);
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx)
            })
        });
        pick_from_plus(&workspace, "up enter", &mut cx);
        let (open, before) = sent(&received, "open");
        assert_eq!(open["cwd"], "/srv/app");
        assert!(before.iter().all(|message| message["type"] != "attach"));
    }

    /// A folder of a machine, grouped by where its sessions run, gets the
    /// `+` a workspace has, with the same menu: New agent in that folder,
    /// New terminal, and Continue last session, the latest one of that
    /// folder only.
    #[gpui_kit::test]
    fn a_folder_group_plus_opens_new_agent_new_terminal_and_continue(cx: &mut TestAppContext) {
        let sessions = vec![
            started("older", "/srv/app", 10),
            started("newer", "/srv/app", 20),
            started("elsewhere", "/srv/other", 30),
        ];
        let (workspace, mut cx, _saved, _scratch, received) =
            served_with(cx, "group-menu", sessions, true);
        let group = "machine-folder-new-session-0-0";
        // First: New agent.
        pick_from_plus_at(&workspace, group, "down enter", &mut cx);
        let (open, _) = sent(&received, "open");
        assert_eq!(open["cwd"], "/srv/app");
        // Third, after New terminal: Continue last session.
        pick_from_plus_at(&workspace, group, "down down down enter", &mut cx);
        let (attach, before) = sent(&received, "attach");
        assert_eq!(attach["session"], "newer");
        assert!(before.iter().all(|message| message["type"] != "open"));
    }

    /// New terminal in a folder group's `+` opens a shell on that machine
    /// in the group's folder.
    #[gpui_kit::test]
    fn a_folder_groups_new_terminal_opens_a_shell_in_its_folder(cx: &mut TestAppContext) {
        use remote::TestTerminalConnections;

        cx.executor().allow_parking();
        let sessions = vec![started("inside", "/srv/app", 10)];
        let (workspace, mut cx, _saved, _scratch, _received) =
            served_with(cx, "group-terminal", sessions, true);
        let mut hello = pi_rpc::remote::plain::hello();
        hello["terminalSessions"] = true.into();
        let (desktop, relay) = relay_pair();
        cx.update(|_, cx| {
            let mut queue = TestTerminalConnections::default();
            queue.0.push_back((desktop, hello));
            cx.set_global(queue);
        });
        // Second: New terminal.
        pick_from_plus_at(
            &workspace,
            "machine-folder-new-session-0-0",
            "down down enter",
            &mut cx,
        );
        let open = next_record(&mut cx, &relay);
        assert_eq!(open["type"], "terminal_open");
        assert_eq!(open["cwd"], "/srv/app");
    }

    /// While its machine offers no terminals, a folder group's `+` has no
    /// New terminal: its second item is Continue last session.
    #[gpui_kit::test]
    fn a_folder_group_plus_without_terminals_skips_new_terminal(cx: &mut TestAppContext) {
        let sessions = vec![started("inside", "/srv/app", 10)];
        let (workspace, mut cx, _saved, _scratch, received) =
            served(cx, "group-no-terminal", sessions);
        pick_from_plus_at(
            &workspace,
            "machine-folder-new-session-0-0",
            "down down enter",
            &mut cx,
        );
        let (attach, before) = sent(&received, "attach");
        assert_eq!(attach["session"], "inside");
        assert!(before.iter().all(|message| message["type"] != "open"));
    }

    /// A folder a machine workspace holds is one row with one `+`: its
    /// sessions list under the workspace, with no group of the same folder.
    #[gpui_kit::test]
    fn a_folder_with_a_workspace_has_no_second_plus(cx: &mut TestAppContext) {
        let sessions = vec![started("inside", "/srv/app", 10)];
        let (workspace, mut cx, saved, _scratch, _received) = served(cx, "group-once", sessions);
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx)
            })
        });
        draw(&mut cx);
        assert!(
            cx.debug_bounds("machine-workspace-new-session-0-0")
                .is_some()
        );
        assert!(cx.debug_bounds("machine-folder-new-session-0-0").is_none());
    }

    /// A local workspace's `+` menu still offers New agent, New terminal
    /// and Continue last session, in that order: its second item opens a
    /// terminal tab in that workspace.
    #[gpui_kit::test]
    fn a_local_workspace_plus_still_opens_a_terminal_second(cx: &mut TestAppContext) {
        let (workspace, mut cx, _saved, _scratch, _received) = served(cx, "local", Vec::new());
        draw(&mut cx);
        let tabs =
            |cx: &mut VisualTestContext| workspace.read_with(cx, |ws, _| ws.spaces[0].tabs.len());
        let before = tabs(&mut cx);
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                let at = gpui_kit::point(gpui_kit::px(10.), gpui_kit::px(10.));
                ws.open_workspace_add_menu(0, at, window, cx)
            })
        });
        draw(&mut cx);
        assert!(workspace.read_with(&cx, |ws, _| ws.popups_open()));
        cx.simulate_keystrokes("down down enter");
        draw(&mut cx);
        assert_eq!(tabs(&mut cx), before + 1);
        let kind = workspace.read_with(&cx, |ws, _| {
            let pane = ws.spaces[0].tabs.last().unwrap().leaves()[0];
            ws.panes[&pane].item.kind
        });
        assert_eq!(kind, super::super::super::PaneKind::Terminal);
    }

    /// A machine workspace's row shows the badge a local one does.
    #[gpui_kit::test]
    fn a_machine_workspace_row_shows_the_workspace_badge(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, _received) = served(cx, "badge", Vec::new());
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx)
            })
        });
        draw(&mut cx);
        let badge = cx
            .debug_bounds("machine-workspace-badge-0-0")
            .expect("no badge");
        let row = cx.debug_bounds("machine-workspace-0-0").unwrap();
        assert!(row.contains(&badge.center()));
    }

    /// Right-click `box`'s first workspace: its menu opens, and these
    /// `keys` pick in it.
    fn pick_from_menu(workspace: &Entity<Workspace>, keys: &str, cx: &mut VisualTestContext) {
        draw(cx);
        let row = cx.debug_bounds("machine-workspace-0-0").unwrap().center();
        cx.simulate_mouse_down(
            row,
            gpui_kit::MouseButton::Right,
            gpui_kit::Modifiers::none(),
        );
        draw(cx);
        assert!(
            workspace.read_with(cx, |ws, _| ws.popups_open()),
            "the right click opened no menu"
        );
        // Off the menu, so no item is chosen by the pointer: keys alone.
        let away = gpui_kit::point(gpui_kit::px(1.), gpui_kit::px(1.));
        cx.simulate_mouse_move(away, None, gpui_kit::Modifiers::none());
        draw(cx);
        cx.simulate_keystrokes(keys);
        draw(cx);
    }

    /// Issue #1235: a right click on a machine opens it in Remote access
    /// alone, without the sidebar's empty-area menu over it.
    #[gpui_kit::test]
    fn a_right_click_on_a_machine_opens_no_menu(cx: &mut TestAppContext) {
        let (workspace, mut cx, _saved, _scratch, _received) = served(cx, "machine-right", vec![]);
        draw(&mut cx);
        let row = cx.debug_bounds("sidebar-machine-0").unwrap().center();
        cx.simulate_mouse_down(
            row,
            gpui_kit::MouseButton::Right,
            gpui_kit::Modifiers::none(),
        );
        draw(&mut cx);
        workspace.read_with(&cx, |ws, _| {
            assert!(matches!(
                ws.overlay,
                Some((super::super::super::Overlay::Settings(_), _))
            ));
            assert!(!ws.popups_open(), "a menu opened over Remote access");
        });
    }

    /// A machine workspace's right-click menu is a local workspace's, with
    /// what runs on that machine, separated as the local one: Rename,
    /// Badge…, Move up / Move down; New agent tab, New terminal tab (only
    /// while the machine offers terminals); New workspace; Delete.
    #[test]
    fn the_right_click_menu_matches_a_local_workspaces() {
        use super::super::super::{SpaceMenuItem::*, SpaceRow};

        let lines = |row: SpaceRow| -> Vec<_> {
            row.entries()
                .into_iter()
                .map(|entry| entry.map(|(item, _)| item))
                .collect()
        };
        let machine = |terminals| {
            lines(SpaceRow::Machine {
                terminals,
                connected: true,
                can_up: true,
                can_down: true,
            })
        };
        let with = [
            Some(Rename),
            Some(Badge),
            Some(MoveUp),
            Some(MoveDown),
            None,
            Some(NewAgentTab),
            Some(NewTerminalTab),
            None,
            Some(NewWorkspace),
            None,
            Some(Delete),
        ];
        assert_eq!(machine(true), with);
        let without: Vec<_> = with
            .into_iter()
            .filter(|item| *item != Some(NewTerminalTab))
            .collect();
        assert_eq!(machine(false), without);
        // A local workspace's own lines, unchanged.
        let local = lines(SpaceRow::Local {
            project_group: true,
            can_delete: false,
        });
        assert_eq!(
            local,
            [
                Some(Rename),
                Some(ProjectGroup),
                Some(Badge),
                None,
                Some(NewAgentTab),
                Some(NewTerminalTab),
                Some(NewCanvasTab),
                Some(NewTowerTab),
                None,
                Some(NewWorkspace),
                None,
                Some(Delete),
            ]
        );
    }

    /// While its machine is away, the items that start something there
    /// are greyed (keys skip them): after Rename and Badge…, the next one
    /// is Delete, and nothing is opened or sent.
    #[gpui_kit::test]
    fn the_right_click_menu_greys_new_tabs_while_the_machine_is_away(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, received) = served(cx, "ctx-away", Vec::new());
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx)
            });
            remote::set_machine_state(
                &saved.fingerprint,
                remote::MachineState::Unreachable("gone".into()),
                cx,
            );
        });
        pick_from_menu(&workspace, "down down down enter", &mut cx);
        workspace.read_with(&cx, |ws, _| {
            assert!(ws.overlay.is_none());
            assert!(ws.machine_spaces.list.is_empty(), "Delete wasn't third");
        });
        sent_nothing(&saved.fingerprint, &received, &mut cx);
    }

    /// New agent tab starts a session in the workspace's folder there.
    #[gpui_kit::test]
    fn the_menus_new_agent_tab_starts_a_session_in_its_folder(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, received) = served(cx, "ctx-agent", Vec::new());
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx)
            })
        });
        // From the end: Delete, New workspace, New agent tab.
        pick_from_menu(&workspace, "up up up enter", &mut cx);
        let (open, _) = sent(&received, "open");
        assert_eq!(open["cwd"], "/srv/app");
    }

    /// New terminal tab opens a shell on that machine in the workspace's
    /// folder.
    #[gpui_kit::test]
    fn the_menus_new_terminal_tab_opens_a_shell_in_its_folder(cx: &mut TestAppContext) {
        use remote::TestTerminalConnections;

        cx.executor().allow_parking();
        let (workspace, mut cx, saved, _scratch, _received) =
            served_with(cx, "ctx-terminal", Vec::new(), true);
        let mut hello = pi_rpc::remote::plain::hello();
        hello["terminalSessions"] = true.into();
        let (desktop, relay) = relay_pair();
        cx.update(|_, cx| {
            let mut queue = TestTerminalConnections::default();
            queue.0.push_back((desktop, hello));
            cx.set_global(queue);
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx)
            })
        });
        // From the end: Delete, New workspace, New terminal tab.
        pick_from_menu(&workspace, "up up up enter", &mut cx);
        let open = next_record(&mut cx, &relay);
        assert_eq!(open["type"], "terminal_open");
        assert_eq!(open["cwd"], "/srv/app");
    }

    /// New workspace opens the folder picker on that machine.
    #[gpui_kit::test]
    fn the_menus_new_workspace_picks_a_folder_on_that_machine(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, _received) = served(cx, "ctx-new", Vec::new());
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx)
            })
        });
        pick_from_menu(&workspace, "up up enter", &mut cx);
        assert!(workspace.read_with(&cx, |ws, _| {
            matches!(
                ws.overlay,
                Some((super::super::super::Overlay::Explorer(_), _))
            )
        }));
    }

    /// Delete forgets the workspace here, and what was dragged under it,
    /// at once (it loses nothing on the machine) and saves; its sessions
    /// list on the machine again. Nothing is sent to the machine.
    #[gpui_kit::test]
    fn the_menus_delete_forgets_it_and_its_pins(cx: &mut TestAppContext) {
        let sessions = vec![listed("inside", Some("/srv/other"))];
        let (workspace, mut cx, saved, _scratch, received) = served(cx, "ctx-delete", sessions);
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx);
                ws.add_machine_space(&saved.fingerprint, "/srv/web", cx);
                let item = super::MachineItem::Session("inside".into());
                ws.machine_spaces.pin(
                    &saved.fingerprint,
                    item,
                    (&saved.fingerprint, Some("/srv/app")),
                );
                // Saved: only the removal asks for another save.
                ws.save_task = None;
            })
        });
        pick_from_menu(&workspace, "up enter", &mut cx);
        let roots = workspace.read_with(&cx, |ws, cx| {
            ws.snapshot(cx)
                .machine_workspaces
                .into_iter()
                .map(|space| space.root)
                .collect::<Vec<_>>()
        });
        assert_eq!(roots, ["/srv/web"]);
        assert!(saved_pins(&workspace, &mut cx).is_empty());
        assert!(workspace.read_with(&cx, |ws, _| ws.save_task.is_some()));
        assert!(cx.debug_bounds("sidebar-remote-session-0-0-0").is_some());
        sent_nothing(&saved.fingerprint, &received, &mut cx);
    }

    /// Badge… opens the local badge picker for the machine workspace: the
    /// icon and color chosen there show on its row and are saved.
    #[gpui_kit::test]
    fn the_menus_badge_picks_its_icon_and_color(cx: &mut TestAppContext) {
        use super::super::super::badge::BadgeTarget;
        use crate::features::workspaces::{Badge, BadgeColor, BadgeIcon};

        let (workspace, mut cx, saved, _scratch, _received) = served(cx, "ctx-badge", Vec::new());
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx)
            })
        });
        pick_from_menu(&workspace, "down down enter", &mut cx);
        let target = BadgeTarget::Machine {
            machine: saved.fingerprint.clone(),
            root: "/srv/app".into(),
        };
        let open = workspace.read_with(&cx, |ws, _| ws.badge_picker.clone());
        assert!(open.is_some_and(|(at, _)| at == target), "no picker for it");
        // As the picker's icon cell, then its color swatch.
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.choose_target_glyph(&target, Some(BadgeIcon::Rocket), cx);
                let badge = Badge {
                    icon: Some(BadgeIcon::Rocket),
                    color: Some(BadgeColor::Teal),
                };
                ws.set_target_badge(&target, badge, cx);
            })
        });
        draw(&mut cx);
        let chosen = Badge {
            icon: Some(BadgeIcon::Rocket),
            color: Some(BadgeColor::Teal),
        };
        let snapshot = workspace.read_with(&cx, |ws, cx| ws.snapshot(cx).machine_workspaces);
        assert_eq!(snapshot[0].badge, chosen);
        // The row draws the saved badge, not one from its name.
        let drawn = workspace.read_with(&cx, |ws, _| {
            super::super::super::badge::Mark::machine(&ws.machine_spaces.list[0]).badge()
        });
        assert_eq!(drawn, chosen);
    }

    /// A machine workspace lists under its machine even with no session;
    /// a session running inside one lists under the innermost, and only
    /// there; the rest stay in the machine's own list. Its `+` opens a
    /// session in its folder there, and the saved state carries it.
    #[gpui_kit::test]
    fn a_machine_workspace_lists_the_sessions_inside_it_under_its_machine(cx: &mut TestAppContext) {
        let sessions = vec![
            listed("inside", Some("/srv/app/src")),
            listed("deeper", Some("/srv/app/web/ui")),
            listed("sibling", Some("/srv/apps")),
            listed("unsaid", None),
        ];
        let (workspace, mut cx, saved, _scratch, received) = served(cx, "nest", sessions);
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                for root in ["/srv/app", "/srv/app/web", "/srv/empty"] {
                    ws.add_machine_space(&saved.fingerprint, root, cx);
                }
                // The same folder again adds nothing.
                ws.add_machine_space(&saved.fingerprint, "/srv/app/", cx);
            })
        });
        draw(&mut cx);
        for row in [
            "machine-workspace-0-0",
            "machine-workspace-0-1",
            // No session there: listed all the same.
            "machine-workspace-0-2",
            "sidebar-remote-session-0-w0-0",
            "sidebar-remote-session-0-w1-0",
            // The machine's own list: the sibling folder's group, then the
            // unsaid one, loose.
            "sidebar-remote-session-0-0-0",
            "sidebar-remote-session-0-loose-0",
        ] {
            assert!(cx.debug_bounds(row).is_some(), "{row} isn't drawn");
        }
        for row in [
            "machine-workspace-0-3",
            "sidebar-remote-session-0-w0-1",
            "sidebar-remote-session-0-0-1",
            "sidebar-remote-session-0-1-0",
            "sidebar-remote-session-0-loose-1",
            "machine-no-sessions",
        ] {
            assert!(cx.debug_bounds(row).is_none(), "{row} is drawn");
        }
        let nested = cx.debug_bounds("sidebar-remote-session-0-w0-0").unwrap();
        let space = cx.debug_bounds("machine-workspace-0-0").unwrap();
        let next = cx.debug_bounds("machine-workspace-0-1").unwrap();
        assert!(space.origin.y < nested.origin.y && nested.origin.y < next.origin.y);

        // Its + menu's New agent: a session in that folder, on that machine.
        let plus = cx
            .debug_bounds("machine-workspace-new-session-0-1")
            .unwrap()
            .center();
        cx.simulate_click(plus, gpui_kit::Modifiers::none());
        draw(&mut cx);
        cx.simulate_keystrokes("down enter");
        draw(&mut cx);
        let (open, _) = sent(&received, "open");
        assert_eq!(open["cwd"], "/srv/app/web");

        let saved_spaces = workspace.read_with(&cx, |ws, cx| ws.snapshot(cx).machine_workspaces);
        let roots: Vec<_> = saved_spaces
            .iter()
            .map(|space| {
                (
                    space.machine.as_str(),
                    space.name.as_str(),
                    space.root.as_str(),
                )
            })
            .collect();
        let machine = saved.fingerprint.as_str();
        assert_eq!(
            roots,
            [
                (machine, "app", "/srv/app"),
                (machine, "web", "/srv/app/web"),
                (machine, "empty", "/srv/empty"),
            ]
        );

        // Folded, its sessions hide; removed, they go back to the machine.
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.toggle_machine_space(&saved.fingerprint, "/srv/app/web", cx);
            })
        });
        draw(&mut cx);
        assert!(cx.debug_bounds("sidebar-remote-session-0-w1-0").is_none());
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.remove_machine_space(&saved.fingerprint, "/srv/app", cx);
                ws.remove_machine_space(&saved.fingerprint, "/srv/app/web", cx);
            })
        });
        draw(&mut cx);
        for row in [
            "sidebar-remote-session-0-0-0",
            "sidebar-remote-session-0-1-0",
            "sidebar-remote-session-0-2-0",
            "sidebar-remote-session-0-loose-0",
        ] {
            assert!(cx.debug_bounds(row).is_some(), "{row} isn't drawn");
        }
        assert!(cx.debug_bounds("machine-workspace-0-0").is_some());
        assert!(cx.debug_bounds("machine-workspace-0-1").is_none());
    }

    /// Removing a machine from the list forgets its workspaces, and only
    /// its own: one of a machine not listed (not loaded yet, say) stays, as
    /// do a listed machine's while it is merely disconnected.
    #[gpui_kit::test]
    fn removing_a_machine_forgets_its_workspaces(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, scratch, _received) = served(cx, "removed", Vec::new());
        // Where the machine list is saved, for the removal to save it.
        std::fs::create_dir_all(scratch.0.join("remote")).unwrap();
        // As `Workspace::new` does; the test's workspace is built without it.
        let _removals =
            cx.update(|_, cx| workspace.update(cx, |_, cx| Workspace::follow_machines(cx)));
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx);
                ws.add_machine_space("not-loaded", "/srv/app", cx);
            });
            remote::set_machine_state(
                &saved.fingerprint,
                remote::MachineState::Unreachable("gone".into()),
                cx,
            );
        });
        draw(&mut cx);
        let machines = |cx: &mut VisualTestContext| -> Vec<String> {
            workspace.read_with(cx, |ws, cx| {
                ws.snapshot(cx)
                    .machine_workspaces
                    .into_iter()
                    .map(|space| space.machine)
                    .collect()
            })
        };
        assert_eq!(
            machines(&mut cx),
            [saved.fingerprint.clone(), "not-loaded".into()]
        );
        cx.update(|_, cx| remote::remove_machine(&saved.fingerprint, cx));
        draw(&mut cx);
        assert_eq!(machines(&mut cx), ["not-loaded".to_string()]);
    }

    /// A machine removed in a run that stopped before its workspaces were
    /// saved without them takes them at the next start, as `Workspace::new`
    /// forgets them; a machine merely not listed keeps its own.
    #[gpui_kit::test]
    fn a_removal_cut_short_still_forgets_at_the_next_start(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, scratch, _received) =
            served(cx, "removed-early", Vec::new());
        std::fs::create_dir_all(scratch.0.join("remote")).unwrap();
        cx.update(|_, cx| remote::remove_machine(&saved.fingerprint, cx));
        // As read back from a `workspaces.json` saved before the removal.
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx);
                ws.add_machine_space("not-loaded", "/srv/app", cx);
            })
        });
        let (store, dir) = (scratch.0.join("settings.json"), scratch.0.join("remote"));
        cx.update(|_, cx| {
            remote::load(Some(store), Some(dir), false, cx);
            workspace.update(cx, |ws, cx| ws.forget_removed_machine_spaces(cx));
        });
        let machines: Vec<String> = workspace.read_with(&cx, |ws, cx| {
            ws.snapshot(cx)
                .machine_workspaces
                .into_iter()
                .map(|space| space.machine)
                .collect()
        });
        assert_eq!(machines, ["not-loaded".to_string()]);
    }

    /// Every session lists once: in its workspace, else in its folder's
    /// group, else loose, in that order.
    #[gpui_kit::test]
    fn every_session_lists_once_and_in_order(cx: &mut TestAppContext) {
        let sessions = vec![
            listed("loose-a", None),
            listed("g1-a", Some("/srv/other")),
            listed("root", Some("/")),
            listed("in", Some("/srv/app")),
            listed("g2-a", Some("/srv/apps")),
            listed("deep", Some("/srv/app/web/x")),
            listed("g1-b", Some("/srv/other/")),
        ];
        let (workspace, mut cx, saved, _scratch, _received) = served(cx, "spaces-once", sessions);
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx);
                ws.add_machine_space(&saved.fingerprint, "/srv/app/web", cx);
            })
        });
        draw(&mut cx);
        let mut drawn = Vec::new();
        for a in ["w0", "w1", "w2", "0", "1", "2", "3", "loose"] {
            for b in 0..8 {
                let row: &'static str =
                    Box::leak(format!("sidebar-remote-session-0-{a}-{b}").into_boxed_str());
                if let Some(at) = cx.debug_bounds(row) {
                    drawn.push((f32::from(at.origin.y) as i32, row));
                }
            }
        }
        let order: Vec<_> = drawn.iter().map(|(_, r)| *r).collect();
        drawn.sort();
        let by_y: Vec<_> = drawn.iter().map(|(_, r)| *r).collect();
        assert_eq!(order, by_y);
        assert_eq!(
            by_y,
            [
                "sidebar-remote-session-0-w0-0",
                "sidebar-remote-session-0-w1-0",
                "sidebar-remote-session-0-0-0",
                "sidebar-remote-session-0-0-1",
                "sidebar-remote-session-0-1-0",
                "sidebar-remote-session-0-loose-0",
                "sidebar-remote-session-0-loose-1",
            ]
        );
    }

    /// With the machines' list unreadable at start, no removal recorded
    /// stands: one left behind for a machine still theirs forgets nothing.
    #[gpui_kit::test]
    fn an_unreadable_machine_list_forgets_no_workspace(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, scratch, _received) =
            served(cx, "spaces-list-unreadable", Vec::new());
        let dir = scratch.0.join("remote");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("machines.json"), "{ not json").unwrap();
        std::fs::write(
            dir.join("machines-removed.json"),
            serde_json::json!([saved.fingerprint]).to_string(),
        )
        .unwrap();
        let store = scratch.0.join("settings.json");
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx);
            });
            remote::load(Some(store), Some(dir), false, cx);
            workspace.update(cx, |ws, cx| ws.forget_removed_machine_spaces(cx));
        });
        assert_eq!(
            workspace.read_with(&cx, |ws, _| ws.machine_spaces.list.len()),
            1
        );
    }

    /// While searching, a machine whose only match is one of its
    /// workspaces' names still lists, with that workspace and not the
    /// others; a workspace holding a matching session lists too.
    #[gpui_kit::test]
    fn searching_finds_a_machine_by_its_workspace(cx: &mut TestAppContext) {
        let sessions = vec![listed("inside", Some("/srv/app/src"))];
        let (workspace, mut cx, saved, _scratch, _received) = served(cx, "search", sessions);
        let search = |query: &'static str, cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                workspace.update(cx, |ws, cx| {
                    ws.tab_search
                        .update(cx, |state, cx| state.set_value(query, window, cx))
                })
            });
            draw(cx);
        };
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx);
                ws.add_machine_space(&saved.fingerprint, "/srv/empty", cx);
            })
        });
        search("EMPT", &mut cx);
        assert!(cx.debug_bounds("sidebar-machine-0").is_some());
        assert!(cx.debug_bounds("machine-workspace-0-1").is_some());
        assert!(cx.debug_bounds("machine-workspace-0-0").is_none());
        search("insi", &mut cx);
        assert!(cx.debug_bounds("machine-workspace-0-0").is_some());
        assert!(cx.debug_bounds("sidebar-remote-session-0-w0-0").is_some());
        assert!(cx.debug_bounds("machine-workspace-0-1").is_none());
        search("nothing-matches", &mut cx);
        assert!(cx.debug_bounds("sidebar-machine-0").is_none());
    }

    /// A machine's folders compare as its own file system does, whatever
    /// this computer's: a session and a shell in `/srv/App` run inside the
    /// workspace on `/srv/app` on a Mac, and outside it on Linux.
    #[gpui_kit::test]
    fn a_machine_workspace_compares_folders_as_its_machine_does(cx: &mut TestAppContext) {
        for (os, inside) in [("macos", true), ("linux", false)] {
            let mut hello = pi_rpc::remote::plain::hello();
            hello["os"] = os.into();
            hello["terminalSessions"] = true.into();
            let sessions = vec![listed("one", Some("/srv/App/src"))];
            let (workspace, mut cx, saved, _scratch, _received) =
                served_greeting(cx, &format!("case-{os}"), sessions, hello);
            cx.update(|_, cx| {
                remote::set_terminal_list(&saved.fingerprint, shells(&[("shell", "/srv/App")]), cx);
                workspace.update(cx, |ws, cx| {
                    ws.add_machine_space(&saved.fingerprint, "/srv/app", cx)
                })
            });
            draw(&mut cx);
            for row in [
                "sidebar-remote-session-0-w0-0",
                "machine-workspace-terminal-0-0-0",
            ] {
                assert_eq!(cx.debug_bounds(row).is_some(), inside, "{row} on {os}");
            }
        }
    }

    /// Searching a workspace by its name shows all it holds, though none of
    /// it matches; the machine's other rows stay out.
    #[gpui_kit::test]
    fn searching_a_machine_workspace_by_name_shows_what_it_holds(cx: &mut TestAppContext) {
        let sessions = vec![
            listed("one", Some("/srv/app/src")),
            listed("two", Some("/srv/other")),
        ];
        let (workspace, mut cx, saved, _scratch, _received) =
            served_with(cx, "search-name", sessions, true);
        cx.update(|window, cx| {
            remote::set_terminal_list(
                &saved.fingerprint,
                shells(&[("shell", "/srv/app"), ("away", "/srv/other")]),
                cx,
            );
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx);
                ws.machine_spaces
                    .rename(&saved.fingerprint, "/srv/app", "Storefront");
                ws.tab_search
                    .update(cx, |state, cx| state.set_value("storef", window, cx))
            })
        });
        draw(&mut cx);
        for row in [
            "machine-workspace-0-0",
            "sidebar-remote-session-0-w0-0",
            "machine-workspace-terminal-0-0-0",
        ] {
            assert!(cx.debug_bounds(row).is_some(), "{row} isn't drawn");
        }
        assert!(cx.debug_bounds("sidebar-remote-session-0-0-0").is_none());
        // The last shell drawn is the workspace's: no other one follows it.
        assert!(drawn_inside(
            &mut cx,
            "detached-relay-terminal",
            "machine-workspace-terminal-0-0-0"
        ));
    }

    /// Folded, a machine workspace shows its sessions' state on its own row
    /// (`machines::folder_tone`, as a folder's row does); open, only they do.
    #[gpui_kit::test]
    fn a_folded_machine_workspace_shows_its_sessions_state(cx: &mut TestAppContext) {
        use pi_rpc::remote::relay::Activity;

        let sessions = vec![
            SessionInfo {
                activity: Some(Activity::Waiting),
                ..listed("one", Some("/srv/app"))
            },
            SessionInfo {
                activity: Some(Activity::Idle),
                ..listed("two", Some("/srv/quiet"))
            },
        ];
        let (workspace, mut cx, saved, _scratch, _received) = served(cx, "tone", sessions);
        let fold = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                workspace.update(cx, |ws, cx| {
                    for root in ["/srv/app", "/srv/quiet"] {
                        ws.toggle_machine_space(&saved.fingerprint, root, cx);
                    }
                })
            });
            draw(cx);
        };
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                for root in ["/srv/app", "/srv/quiet"] {
                    ws.add_machine_space(&saved.fingerprint, root, cx);
                }
            })
        });
        draw(&mut cx);
        assert!(cx.debug_bounds("machine-workspace-status-0-0").is_none());
        fold(&mut cx);
        assert!(drawn_inside(
            &mut cx,
            "machine-workspace-status-0-0",
            "machine-workspace-0-0"
        ));
        assert!(cx.debug_bounds("machine-workspace-status-0-1").is_none());
    }

    /// "No sessions yet" waits for the machine to say what it runs: neither
    /// the machine nor a workspace of it says so before its shells are
    /// listed, nor connected again before its sessions are.
    #[gpui_kit::test]
    fn no_sessions_shows_only_once_the_machine_listed_what_it_runs(cx: &mut TestAppContext) {
        const MACHINE: &str = "machine-no-sessions";
        const SPACE: &str = "machine-workspace-no-sessions-0-0";
        cx.executor().allow_parking();
        let (workspace, mut cx, saved, _scratch, _received) =
            served_with(cx, "unlisted", Vec::new(), true);
        let machine = saved.fingerprint.clone();
        let says = |cx: &mut VisualTestContext| {
            draw(cx);
            let on_machine = cx.debug_bounds(MACHINE).is_some();
            cx.update(|_, cx| {
                workspace.update(cx, |ws, cx| ws.add_machine_space(&machine, "/srv/app", cx))
            });
            draw(cx);
            let in_space = cx.debug_bounds(SPACE).is_some();
            cx.update(|_, cx| {
                workspace.update(cx, |ws, cx| {
                    ws.remove_machine_space(&machine, "/srv/app", cx)
                })
            });
            (on_machine, in_space)
        };
        assert_eq!(says(&mut cx), (false, false), "its shells aren't listed");
        cx.update(|_, cx| remote::set_terminal_list(&machine, Vec::new(), cx));
        assert_eq!(says(&mut cx), (true, true), "it listed nothing");
        let (desktop, _relay) = relay_pair();
        let hello = pi_rpc::remote::plain::hello();
        cx.update(|_, cx| remote::reconnect(&machine, Some(desktop), &hello, cx));
        assert_eq!(says(&mut cx), (false, false), "its sessions aren't listed");
    }

    /// A machine workspace's `+` shows only while its machine is
    /// connected; the workspace itself stays.
    #[gpui_kit::test]
    fn the_plus_hides_while_the_machine_is_away(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, _received) = served(cx, "away", Vec::new());
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx)
            })
        });
        draw(&mut cx);
        assert!(
            cx.debug_bounds("machine-workspace-new-session-0-0")
                .is_some()
        );
        cx.update(|_, cx| {
            remote::set_machine_state(
                &saved.fingerprint,
                remote::MachineState::Unreachable("gone".into()),
                cx,
            );
        });
        draw(&mut cx);
        assert!(cx.debug_bounds("machine-workspace-0-0").is_some());
        assert!(
            cx.debug_bounds("machine-workspace-new-session-0-0")
                .is_none()
        );
    }

    /// A machine workspace with nothing inside says so, as a local one
    /// does: not when folded, holding a session, listed by a search that
    /// may hide its sessions, or while its machine is away and can't tell.
    #[gpui_kit::test]
    fn an_empty_machine_workspace_says_it_has_no_sessions(cx: &mut TestAppContext) {
        let sessions = vec![listed("inside", Some("/srv/app/src"))];
        let (workspace, mut cx, saved, _scratch, _received) = served(cx, "empty", sessions);
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx);
                ws.add_machine_space(&saved.fingerprint, "/srv/empty", cx);
            })
        });
        let toggle = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                workspace.update(cx, |ws, cx| {
                    ws.toggle_machine_space(&saved.fingerprint, "/srv/empty", cx)
                })
            });
            draw(cx);
        };
        draw(&mut cx);
        assert!(
            cx.debug_bounds("machine-workspace-no-sessions-0-1")
                .is_some()
        );
        assert!(
            cx.debug_bounds("machine-workspace-no-sessions-0-0")
                .is_none()
        );
        toggle(&mut cx);
        assert!(
            cx.debug_bounds("machine-workspace-no-sessions-0-1")
                .is_none()
        );
        toggle(&mut cx);
        assert!(
            cx.debug_bounds("machine-workspace-no-sessions-0-1")
                .is_some()
        );
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.tab_search
                    .update(cx, |state, cx| state.set_value("empt", window, cx))
            })
        });
        draw(&mut cx);
        assert!(cx.debug_bounds("machine-workspace-0-1").is_some());
        assert!(
            cx.debug_bounds("machine-workspace-no-sessions-0-1")
                .is_none()
        );
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.tab_search
                    .update(cx, |state, cx| state.set_value("", window, cx))
            })
        });
        cx.update(|_, cx| {
            remote::set_machine_state(
                &saved.fingerprint,
                remote::MachineState::Unreachable("gone".into()),
                cx,
            );
        });
        draw(&mut cx);
        assert!(cx.debug_bounds("machine-workspace-0-1").is_some());
        assert!(
            cx.debug_bounds("machine-workspace-no-sessions-0-1")
                .is_none()
        );
    }

    /// Picking a folder that already is one of the machine's workspaces
    /// adds nothing and unfolds that one, so it shows.
    #[gpui_kit::test]
    fn picking_an_added_folder_again_unfolds_it(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, _received) = served(cx, "again", Vec::new());
        let spaces = cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx);
                ws.toggle_machine_space(&saved.fingerprint, "/srv/app", cx);
                ws.add_machine_space(&saved.fingerprint, "/srv/app/", cx);
                ws.machine_spaces.list.clone()
            })
        });
        assert_eq!(spaces.len(), 1);
        assert!(spaces[0].sidebar_expanded);
    }

    /// Renaming in place: Enter and leaving the field apply the name,
    /// Escape puts the old one back.
    #[gpui_kit::test]
    fn renaming_applies_on_enter_or_blur_and_escape_cancels(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, _received) = served(cx, "rename", Vec::new());
        let machine = saved.fingerprint.clone();
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| ws.add_machine_space(&machine, "/srv/app", cx))
        });
        draw(&mut cx);
        let type_name = |name: &'static str, cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                workspace.update(cx, |ws, cx| {
                    ws.start_machine_space_rename(&machine, "/srv/app", window, cx);
                    let input = ws.machine_spaces.rename.as_ref().unwrap().input.clone();
                    input.update(cx, |state, cx| state.set_value(name, window, cx));
                })
            });
            draw(cx);
        };
        let name = |cx: &mut VisualTestContext| {
            workspace.read_with(cx, |ws, _| ws.machine_spaces.list[0].name.clone())
        };
        type_name("web", &mut cx);
        cx.simulate_keystrokes("enter");
        draw(&mut cx);
        assert_eq!(name(&mut cx), "web");
        type_name("site", &mut cx);
        cx.simulate_keystrokes("escape");
        draw(&mut cx);
        assert_eq!(name(&mut cx), "web");
        assert!(workspace.read_with(&cx, |ws, _| ws.machine_spaces.rename.is_none()));
        // GPUI tells of a blur only in an active window.
        cx.update(|window, _| window.activate_window());
        type_name("docs", &mut cx);
        cx.update(|window, cx| workspace.update(cx, |ws, cx| ws.focus.focus(window, cx)));
        draw(&mut cx);
        assert_eq!(name(&mut cx), "docs");
    }

    /// A machine with no workspace of its own lists its sessions by the
    /// folder each runs in, in its server's order, then the unsaid one.
    #[gpui_kit::test]
    fn a_machine_without_workspaces_lists_its_sessions_by_folder(cx: &mut TestAppContext) {
        let sessions = vec![
            listed("one", Some("/srv/app")),
            listed("two", Some("/srv/other")),
            listed("three", None),
        ];
        let (_workspace, mut cx, _saved, _scratch, _received) = served(cx, "flat", sessions);
        draw(&mut cx);
        let rows: Vec<_> = [
            "sidebar-remote-session-0-0-0",
            "sidebar-remote-session-0-1-0",
            "sidebar-remote-session-0-loose-0",
        ]
        .into_iter()
        .map(|row| cx.debug_bounds(row).expect(row).origin.y)
        .collect();
        assert!(rows.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(
            cx.debug_bounds("sidebar-remote-session-0-loose-1")
                .is_none()
        );
        assert!(cx.debug_bounds("machine-workspace-0-0").is_none());
    }

    /// `box`'s shells as it lists them: each id and the folder it runs in.
    fn shells(list: &[(&str, &str)]) -> Vec<remote::TerminalInfo> {
        list.iter()
            .map(|(terminal, cwd)| remote::TerminalInfo {
                terminal: (*terminal).into(),
                cwd: (*cwd).into(),
            })
            .collect()
    }

    /// Shell `id` of `box` shown in a pane of its own, as a relay terminal.
    fn show_shell(
        workspace: &Entity<Workspace>,
        saved: &SavedMachine,
        id: &str,
        cx: &mut VisualTestContext,
    ) -> Connection {
        let (desktop, relay) = relay_pair();
        let machine = saved.fingerprint.clone();
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                let shell = remote::RelayTerminal::for_test(desktop, id);
                ws.show_relay_terminal(machine, "box · shell".into(), shell, None, window, cx);
            })
        });
        relay
    }

    /// Whether the row `selector` names is drawn inside the row `holder`.
    fn drawn_inside(
        cx: &mut VisualTestContext,
        selector: &'static str,
        holder: &'static str,
    ) -> bool {
        match (cx.debug_bounds(selector), cx.debug_bounds(holder)) {
            (Some(row), Some(holder)) => holder.contains(&row.center()),
            _ => false,
        }
    }

    /// A machine's shells whose folder is inside one of its workspaces
    /// list under it (the innermost), open in a pane or not, and not in the
    /// machine's own list.
    #[gpui_kit::test]
    fn a_terminal_inside_a_machine_workspace_lists_under_it(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (workspace, mut cx, saved, _scratch, _received) =
            served_with(cx, "terminals-in", Vec::new(), true);
        cx.update(|_, cx| {
            remote::set_terminal_list(
                &saved.fingerprint,
                shells(&[("shell", "/srv/app/src"), ("deeper", "/srv/app/web/ui")]),
                cx,
            );
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx);
                ws.add_machine_space(&saved.fingerprint, "/srv/app/web", cx);
            })
        });
        let _shell = show_shell(&workspace, &saved, "shell", &mut cx);
        draw(&mut cx);
        for row in [
            "machine-workspace-terminal-0-0-0",
            "machine-workspace-terminal-0-1-0",
        ] {
            assert!(cx.debug_bounds(row).is_some(), "{row} isn't drawn");
        }
        for row in [
            "machine-workspace-terminal-0-0-1",
            "machine-workspace-terminal-0-1-1",
            "machine-no-sessions",
        ] {
            assert!(cx.debug_bounds(row).is_none(), "{row} is drawn");
        }
        // The open shell under the outer one, the listed one under the inner.
        assert!(drawn_inside(
            &mut cx,
            "open-relay-terminal",
            "machine-workspace-terminal-0-0-0"
        ));
        assert!(drawn_inside(
            &mut cx,
            "detached-relay-terminal",
            "machine-workspace-terminal-0-1-0"
        ));
        let outer = cx.debug_bounds("machine-workspace-0-0").unwrap();
        let nested = cx.debug_bounds("machine-workspace-terminal-0-0-0").unwrap();
        let inner = cx.debug_bounds("machine-workspace-0-1").unwrap();
        assert!(outer.origin.y < nested.origin.y && nested.origin.y < inner.origin.y);

        // Folded, its shells hide with its sessions.
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.toggle_machine_space(&saved.fingerprint, "/srv/app", cx)
            })
        });
        draw(&mut cx);
        assert!(
            cx.debug_bounds("machine-workspace-terminal-0-0-0")
                .is_none()
        );
        assert!(
            cx.debug_bounds("machine-workspace-terminal-0-1-0")
                .is_some()
        );
    }

    /// A machine's shells outside every workspace of it (a sibling folder
    /// too) stay in the machine's own list, after its workspaces.
    #[gpui_kit::test]
    fn a_terminal_outside_the_machine_workspaces_stays_in_its_list(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (workspace, mut cx, saved, _scratch, _received) =
            served_with(cx, "terminals-out", Vec::new(), true);
        cx.update(|_, cx| {
            remote::set_terminal_list(
                &saved.fingerprint,
                shells(&[("shell", "/srv/apps"), ("other", "/srv/other")]),
                cx,
            );
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx)
            })
        });
        let _shell = show_shell(&workspace, &saved, "shell", &mut cx);
        draw(&mut cx);
        assert!(
            cx.debug_bounds("machine-workspace-terminal-0-0-0")
                .is_none()
        );
        let space = cx.debug_bounds("machine-workspace-0-0").unwrap();
        for row in ["open-relay-terminal", "detached-relay-terminal"] {
            let drawn = cx.debug_bounds(row).unwrap_or_else(|| panic!("{row}"));
            assert!(space.origin.y < drawn.origin.y, "{row}");
        }
    }

    /// A shell the workspace's New terminal opens lists under it at once,
    /// before its machine lists its shells again.
    #[gpui_kit::test]
    fn a_terminal_the_workspace_opens_lists_under_it_at_once(cx: &mut TestAppContext) {
        use remote::TestTerminalConnections;
        use serde_json::json;

        cx.executor().allow_parking();
        let (workspace, mut cx, saved, _scratch, _received) =
            served_with(cx, "terminals-new", Vec::new(), true);
        let mut hello = pi_rpc::remote::plain::hello();
        hello["terminalSessions"] = true.into();
        let (desktop, relay) = relay_pair();
        // The listing asked after the open is never answered.
        let (lister, _unanswered) = relay_pair();
        cx.update(|_, cx| {
            remote::set_terminal_list(&saved.fingerprint, Vec::new(), cx);
            let mut queue = TestTerminalConnections::default();
            queue.0.push_back((desktop, hello.clone()));
            queue.0.push_back((lister, hello));
            cx.set_global(queue);
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx)
            })
        });
        // Second: New terminal.
        pick_from_plus(&workspace, "down down enter", &mut cx);
        let open = next_record(&mut cx, &relay);
        assert_eq!(open["type"], "terminal_open");
        assert_eq!(open["cwd"], "/srv/app");
        relay
            .send(&json!({"type":"terminal_opened", "id":open["id"], "terminal":"t1"}))
            .unwrap();
        redraw_until(&mut cx, |cx| {
            workspace.read_with(cx, |ws, cx| {
                ws.relay_terminal_pane(&saved.fingerprint, "t1", cx)
                    .is_some()
            })
        });
        draw(&mut cx);
        assert!(drawn_inside(
            &mut cx,
            "open-relay-terminal",
            "machine-workspace-terminal-0-0-0"
        ));
    }

    /// Drag the row `from` and drop it on the row `onto`, as a person does.
    fn drag(cx: &mut VisualTestContext, from: &'static str, onto: &'static str) {
        use gpui_kit::{Modifiers, MouseButton, point, px};

        draw(cx);
        let start = cx.debug_bounds(from).expect(from).center();
        let end = cx.debug_bounds(onto).expect(onto).center();
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(
            point(start.x + px(8.), start.y),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        cx.run_until_parked();
        cx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::none());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        draw(cx);
    }

    /// What the saved state pins: (kind and id, root).
    fn saved_pins(
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) -> Vec<(super::MachineItem, Option<String>)> {
        workspace.read_with(cx, |ws, cx| {
            ws.snapshot(cx)
                .machine_pins
                .into_iter()
                .map(|pin| (pin.item, pin.root))
                .collect()
        })
    }

    /// Nothing that changes where a session or shell runs was sent to
    /// `machine`.
    fn sent_nothing(
        machine: &str,
        received: &std::sync::mpsc::Receiver<serde_json::Value>,
        cx: &mut VisualTestContext,
    ) {
        let kinds: Vec<_> = sent_until_now(machine, received, cx)
            .iter()
            .map(|message| message["type"].to_string())
            .collect();
        for kind in ["\"open\"", "\"attach\"", "\"close\"", "\"terminal_open\""] {
            assert!(!kinds.iter().any(|sent| sent == kind), "{kind} sent");
        }
    }

    /// A machine's shells, open in a pane or not, dragged onto one of its
    /// workspaces list under it whatever folder they run in, and the saved
    /// state carries it: restored, they list there again. Nothing is sent
    /// to the machine. Once the machine lists its shells without one, that
    /// one's pin goes; a shell open in a pane keeps its own.
    #[gpui_kit::test]
    fn dragging_a_terminal_onto_a_machine_workspace_lists_it_there(cx: &mut TestAppContext) {
        use super::MachineItem::Terminal;

        cx.executor().allow_parking();
        let (workspace, mut cx, saved, _scratch, received) =
            served_with(cx, "drag-terminal", Vec::new(), true);
        cx.update(|_, cx| {
            remote::set_terminal_list(
                &saved.fingerprint,
                shells(&[("shell", "/srv/other"), ("other", "/srv/other")]),
                cx,
            );
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx)
            })
        });
        let _shell = show_shell(&workspace, &saved, "shell", &mut cx);
        draw(&mut cx);
        assert!(
            cx.debug_bounds("machine-workspace-terminal-0-0-0")
                .is_none()
        );
        drag(&mut cx, "open-relay-terminal", "machine-workspace-0-0");
        assert!(drawn_inside(
            &mut cx,
            "open-relay-terminal",
            "machine-workspace-terminal-0-0-0"
        ));
        drag(&mut cx, "detached-relay-terminal", "machine-workspace-0-0");
        assert!(drawn_inside(
            &mut cx,
            "detached-relay-terminal",
            "machine-workspace-terminal-0-0-1"
        ));
        let root = Some("/srv/app".to_string());
        assert_eq!(
            saved_pins(&workspace, &mut cx),
            [
                (Terminal("shell".into()), root.clone()),
                (Terminal("other".into()), root.clone()),
            ]
        );
        sent_nothing(&saved.fingerprint, &received, &mut cx);

        // Restored from the saved state, they list there again.
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                let state = ws.snapshot(cx);
                ws.machine_spaces = super::MachineSpaces::restored(
                    state.machine_workspaces,
                    state.machine_pins,
                    state.machine_orders,
                    state.folded_machines,
                );
            })
        });
        draw(&mut cx);
        assert!(drawn_inside(
            &mut cx,
            "detached-relay-terminal",
            "machine-workspace-terminal-0-0-1"
        ));

        // As `Workspace::new` does; the test's workspace is built without it.
        let _follow =
            cx.update(|_, cx| workspace.update(cx, |_, cx| Workspace::follow_machines(cx)));
        cx.update(|_, cx| remote::set_terminal_list(&saved.fingerprint, Vec::new(), cx));
        draw(&mut cx);
        assert_eq!(
            saved_pins(&workspace, &mut cx),
            [(Terminal("shell".into()), root)]
        );
    }

    /// A machine's session dragged onto one of its workspaces lists under
    /// it; dragged back onto the machine, in the machine's own list again,
    /// even one whose folder is inside the workspace. Nothing is sent to
    /// the machine.
    #[gpui_kit::test]
    fn dragging_a_session_in_and_out_of_a_machine_workspace(cx: &mut TestAppContext) {
        use super::MachineItem::Session;

        let sessions = vec![
            listed("away", Some("/srv/other")),
            listed("inside", Some("/srv/app/src")),
        ];
        let (workspace, mut cx, saved, _scratch, received) = served(cx, "drag-session", sessions);
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx)
            })
        });
        draw(&mut cx);
        assert!(cx.debug_bounds("sidebar-remote-session-0-w0-1").is_none());
        drag(
            &mut cx,
            "sidebar-remote-session-0-0-0",
            "machine-workspace-0-0",
        );
        // Both under it now: the dragged one, in its server's order.
        assert!(cx.debug_bounds("sidebar-remote-session-0-w0-1").is_some());
        assert!(cx.debug_bounds("sidebar-remote-session-0-0-0").is_none());
        let root = Some("/srv/app".to_string());
        assert_eq!(
            saved_pins(&workspace, &mut cx),
            [(Session("away".into()), root)]
        );

        // The one inside by its folder, dragged onto the machine: in its own
        // list, by folder.
        drag(
            &mut cx,
            "sidebar-remote-session-0-w0-1",
            "sidebar-machine-0",
        );
        assert!(cx.debug_bounds("sidebar-remote-session-0-0-0").is_some());
        assert!(cx.debug_bounds("sidebar-remote-session-0-w0-1").is_none());
        // The other, back onto the machine too: a group each.
        drag(
            &mut cx,
            "sidebar-remote-session-0-w0-0",
            "sidebar-machine-0",
        );
        assert!(cx.debug_bounds("sidebar-remote-session-0-1-0").is_some());
        assert!(cx.debug_bounds("sidebar-remote-session-0-w0-0").is_none());
        assert_eq!(
            saved_pins(&workspace, &mut cx),
            [
                (Session("away".into()), None),
                (Session("inside".into()), None)
            ]
        );
        sent_nothing(&saved.fingerprint, &received, &mut cx);
    }

    /// A machine with no workspace of its own lists its shells as before:
    /// open ones, then the rest, after its sessions.
    #[gpui_kit::test]
    fn a_machine_without_workspaces_lists_its_terminals_as_before(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let sessions = vec![listed("one", Some("/srv/app"))];
        let (workspace, mut cx, saved, _scratch, _received) =
            served_with(cx, "terminals-flat", sessions, true);
        cx.update(|_, cx| {
            remote::set_terminal_list(
                &saved.fingerprint,
                shells(&[("shell", "/srv/app"), ("other", "/srv/app/src")]),
                cx,
            )
        });
        let _shell = show_shell(&workspace, &saved, "shell", &mut cx);
        draw(&mut cx);
        let rows: Vec<_> = [
            "sidebar-remote-session-0-0-0",
            "open-relay-terminal",
            "detached-relay-terminal",
        ]
        .into_iter()
        .map(|row| cx.debug_bounds(row).expect(row).origin.y)
        .collect();
        assert!(rows.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(
            cx.debug_bounds("machine-workspace-terminal-0-0-0")
                .is_none()
        );
    }

    /// While searching, a folded workspace holding a match unfolds to show
    /// it; once the search is cleared, it is folded again, as saved.
    #[gpui_kit::test]
    fn searching_shows_a_match_inside_a_folded_workspace(cx: &mut TestAppContext) {
        let sessions = vec![listed("inside", Some("/srv/app/src"))];
        let (workspace, mut cx, saved, _scratch, _received) = served(cx, "search-folded", sessions);
        let search = |query: &'static str, cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                workspace.update(cx, |ws, cx| {
                    ws.tab_search
                        .update(cx, |state, cx| state.set_value(query, window, cx))
                })
            });
            draw(cx);
        };
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx);
                ws.toggle_machine_space(&saved.fingerprint, "/srv/app", cx);
            })
        });
        draw(&mut cx);
        assert!(cx.debug_bounds("sidebar-remote-session-0-w0-0").is_none());
        search("insi", &mut cx);
        assert!(cx.debug_bounds("sidebar-remote-session-0-w0-0").is_some());
        search("", &mut cx);
        assert!(cx.debug_bounds("sidebar-remote-session-0-w0-0").is_none());
        let folded = workspace.read_with(&cx, |ws, cx| {
            ws.snapshot(cx)
                .machine_workspaces
                .iter()
                .all(|space| !space.sidebar_expanded)
        });
        assert!(folded, "searching changed the saved fold");
    }

    /// A shell lists where its machine last listed it, even once that list
    /// is gone with the connection: not back where it was opened.
    #[gpui_kit::test]
    fn a_terminal_stays_where_its_machine_last_listed_it(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (workspace, mut cx, saved, _scratch, _received) =
            served_with(cx, "terminals-moved", Vec::new(), true);
        // As `Workspace::new` does; the test's workspace is built without it.
        let _follow =
            cx.update(|_, cx| workspace.update(cx, |_, cx| Workspace::follow_machines(cx)));
        let machine = saved.fingerprint.clone();
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&machine, "/srv/app", cx);
                ws.add_machine_space(&machine, "/srv/web", cx);
                ws.machine_spaces
                    .opened(&machine, "shell", "/srv/app", |_, _| true);
            })
        });
        let _shell = show_shell(&workspace, &saved, "shell", &mut cx);
        draw(&mut cx);
        assert!(drawn_inside(
            &mut cx,
            "open-relay-terminal",
            "machine-workspace-terminal-0-0-0"
        ));
        // A `cd`: the machine lists it in the other workspace's folder.
        cx.update(|_, cx| {
            remote::set_terminal_list(&machine, shells(&[("shell", "/srv/web")]), cx)
        });
        draw(&mut cx);
        assert!(drawn_inside(
            &mut cx,
            "open-relay-terminal",
            "machine-workspace-terminal-0-1-0"
        ));
        // The connection drops, and its list of shells with it.
        cx.update(|_, cx| remote::reconnect(&machine, None, &pi_rpc::remote::plain::hello(), cx));
        draw(&mut cx);
        assert!(drawn_inside(
            &mut cx,
            "open-relay-terminal",
            "machine-workspace-terminal-0-1-0"
        ));
    }

    /// The rows over a machine's sessions, a workspace's and a folder's, say
    /// where their folder is and, only while folded, their most urgent state.
    #[gpui_kit::test]
    fn a_folded_row_describes_its_folder_and_state(cx: &mut TestAppContext) {
        use pi_rpc::remote::relay::Activity;

        let waiting = |id: &str, cwd: &str| SessionInfo {
            activity: Some(Activity::Waiting),
            ..listed(id, Some(cwd))
        };
        let sessions = vec![waiting("one", "/one/app"), waiting("two", "/two/app")];
        let (workspace, mut cx, saved, _scratch, _received) = served(cx, "described", sessions);
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/one/app", cx)
            })
        });
        cx.simulate_accessibility_activation();
        draw(&mut cx);
        let folder = format!("sidebar-remote-folder-{}\u{1}/two/app", saved.fingerprint);
        let described = |cx: &mut VisualTestContext| -> Vec<String> {
            draw(cx);
            let tree: serde_json::Value = cx
                .update(|window, _| window.debug_a11y_tree_json())
                .and_then(|json| serde_json::from_str(&json).ok())
                .expect("an accessibility tree");
            ["machine-workspace-0-0", &folder]
                .iter()
                .map(|id| {
                    let element = format!("Name({id:?})");
                    let node = tree["nodes"]
                        .as_object()
                        .and_then(|nodes| {
                            nodes.values().find(|node| node["element_id"] == *element)
                        })
                        .unwrap_or_else(|| panic!("no node for {element}"));
                    node["aria"]["description"]
                        .as_str()
                        .unwrap_or_else(|| panic!("no description in {node}"))
                        .to_owned()
                })
                .collect()
        };
        assert_eq!(described(&mut cx), ["/one/app", "/two/app"]);
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.toggle_machine_space(&saved.fingerprint, "/one/app", cx);
                ws.remote_closed
                    .insert(format!("{}\u{1}/two/app", saved.fingerprint));
            })
        });
        assert_eq!(
            described(&mut cx),
            [
                "/one/app · An agent here needs you",
                "/two/app · An agent here needs you"
            ]
        );
    }

    /// A search shows every row open: a click on one then changes nothing,
    /// neither on screen nor in the fold that comes back after.
    #[gpui_kit::test]
    fn a_click_while_searching_keeps_the_folds(cx: &mut TestAppContext) {
        let sessions = vec![
            listed("found one", Some("/one/app")),
            listed("found two", Some("/two/app")),
        ];
        let (workspace, mut cx, saved, _scratch, _received) = served(cx, "search-click", sessions);
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/one/app", cx)
            })
        });
        let search = |query: &'static str, cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                workspace.update(cx, |ws, cx| {
                    ws.tab_search
                        .update(cx, |state, cx| state.set_value(query, window, cx))
                })
            });
            draw(cx);
        };
        search("found", &mut cx);
        // A folder's row is the one right above its first session.
        let click_both = |cx: &mut VisualTestContext| {
            let session = cx.debug_bounds("sidebar-remote-session-0-0-0").unwrap();
            let folder = gpui_kit::point(session.center().x, session.top() - gpui_kit::px(10.));
            let space = cx.debug_bounds("machine-workspace-0-0").unwrap().center();
            cx.simulate_click(folder, gpui_kit::Modifiers::none());
            cx.simulate_click(space, gpui_kit::Modifiers::none());
            draw(cx);
        };
        let shown = |cx: &mut VisualTestContext| {
            [
                "sidebar-remote-session-0-w0-0",
                "sidebar-remote-session-0-0-0",
            ]
            .map(|row| cx.debug_bounds(row).is_some())
        };
        click_both(&mut cx);
        search("", &mut cx);
        assert_eq!(shown(&mut cx), [true, true]);
        // The same clicks fold them once the search is over.
        click_both(&mut cx);
        assert_eq!(shown(&mut cx), [false, false]);
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let at = cx.debug_bounds(selector).expect(selector).center();
        cx.simulate_click(at, gpui_kit::Modifiers::none());
        draw(cx);
    }

    /// A machine folds to its row, which keeps the most urgent state in it;
    /// the fold is saved, a search shows it open and folding never selects.
    #[gpui_kit::test]
    fn a_machine_folds_to_its_row_and_stays_folded(cx: &mut TestAppContext) {
        use pi_rpc::remote::relay::Activity;

        let sessions = vec![SessionInfo {
            activity: Some(Activity::Waiting),
            ..listed("inside", Some("/srv/app"))
        }];
        let (workspace, mut cx, saved, _scratch, _received) = served(cx, "fold-machine", sessions);
        let chevron = "sidebar-machine-chevron-0";
        let row = "sidebar-remote-session-0-0-0";
        let status = "sidebar-machine-status-0";
        draw(&mut cx);
        assert!(cx.debug_bounds(row).is_some());
        assert!(cx.debug_bounds(status).is_none());

        click(chevron, &mut cx);
        assert!(cx.debug_bounds(row).is_none());
        assert!(drawn_inside(&mut cx, status, "sidebar-machine-0"));
        assert!(workspace.read_with(&cx, |ws, _| ws.selected_machine.is_none()));
        let folded = workspace.read_with(&cx, |ws, cx| ws.snapshot(cx).folded_machines);
        assert_eq!(folded, std::slice::from_ref(&saved.fingerprint));

        let search = |query: &'static str, cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                workspace.update(cx, |ws, cx| {
                    ws.tab_search
                        .update(cx, |state, cx| state.set_value(query, window, cx))
                })
            });
            draw(cx);
        };
        search("insi", &mut cx);
        assert!(cx.debug_bounds(row).is_some());
        click(chevron, &mut cx);
        search("", &mut cx);
        assert!(cx.debug_bounds(row).is_none(), "a search changed the fold");

        // A workspace added there shows.
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx)
            })
        });
        draw(&mut cx);
        assert!(cx.debug_bounds("machine-workspace-0-0").is_some());

        // A machine removed leaves no fold behind.
        workspace.update(&mut cx, |ws, cx| {
            ws.fold_machines(std::slice::from_ref(&saved.fingerprint), true, cx);
            assert!(ws.machine_spaces.forget_machines(|_| true));
            assert!(ws.machine_spaces.folded.is_empty());
        });
    }

    /// The section's button folds every machine and, all folded, unfolds
    /// them; with only some folded it folds the rest.
    #[gpui_kit::test]
    fn one_button_folds_and_unfolds_every_machine(cx: &mut TestAppContext) {
        let sessions = || vec![listed("one", Some("/srv/app"))];
        let (workspace, mut cx, saved, _scratch, _received) = served(cx, "fold-all", sessions());
        let other = SavedMachine::over_ssh(&SshAddress::parse("ssh://me@other").unwrap());
        let (ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let connection =
            pi_rpc::remote::Connection::plain(pi_rpc::remote::Stream::Unix(ours), "other".into())
                .unwrap();
        let hello = pi_rpc::remote::plain::hello();
        cx.update(|_, cx| {
            remote::serve_machine(other.clone(), connection, &hello, sessions(), cx);
        });
        draw(&mut cx);
        let shown = |cx: &mut VisualTestContext| {
            [
                "sidebar-remote-session-0-0-0",
                "sidebar-remote-session-1-0-0",
            ]
            .map(|row| cx.debug_bounds(row).is_some())
        };
        assert_eq!(shown(&mut cx), [true, true]);
        click("sidebar-machine-chevron-0", &mut cx);
        assert_eq!(shown(&mut cx), [false, true]);
        click("sidebar-fold-machines", &mut cx);
        assert_eq!(shown(&mut cx), [false, false]);
        let mut folded = vec![saved.fingerprint, other.fingerprint];
        folded.sort();
        workspace.read_with(&cx, |ws, cx| {
            assert_eq!(ws.snapshot(cx).folded_machines, folded)
        });
        click("sidebar-fold-machines", &mut cx);
        assert_eq!(shown(&mut cx), [true, true]);
    }

    /// A machine workspace's `+` tells a screen reader whether its menu is
    /// open: only the one whose menu shows is expanded.
    #[gpui_kit::test]
    fn the_plus_says_whether_its_menu_is_open(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, _received) =
            served(cx, "plus-expanded", Vec::new());
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx);
                ws.add_machine_space(&saved.fingerprint, "/srv/web", cx);
            })
        });
        cx.simulate_accessibility_activation();
        draw(&mut cx);
        let expanded = |cx: &mut VisualTestContext| -> Vec<Option<bool>> {
            draw(cx);
            let tree: serde_json::Value = cx
                .update(|window, _| window.debug_a11y_tree_json())
                .and_then(|json| serde_json::from_str(&json).ok())
                .expect("an accessibility tree");
            ["0-0", "0-1"]
                .iter()
                .map(|at| {
                    let element = format!("Name(\"machine-workspace-new-session-{at}\")");
                    let node = tree["nodes"]
                        .as_object()
                        .and_then(|nodes| {
                            nodes.values().find(|node| node["element_id"] == *element)
                        })
                        .unwrap_or_else(|| panic!("no node for {element}"));
                    node["aria"]["expanded"].as_bool()
                })
                .collect()
        };
        assert_eq!(expanded(&mut cx), [Some(false), Some(false)]);
        let plus = cx
            .debug_bounds("machine-workspace-new-session-0-0")
            .unwrap()
            .center();
        cx.simulate_click(plus, gpui_kit::Modifiers::none());
        assert!(workspace.read_with(&cx, |ws, _| ws.popups_open()));
        assert_eq!(expanded(&mut cx), [Some(true), Some(false)]);
        cx.simulate_keystrokes("escape");
        assert!(!workspace.read_with(&cx, |ws, _| ws.popups_open()));
        assert_eq!(expanded(&mut cx), [Some(false), Some(false)]);
    }

    /// A session closed with undo is hidden, not gone: what was dragged
    /// for it stays, so undoing the close finds it where it was.
    #[gpui_kit::test]
    fn a_session_closed_with_undo_keeps_its_pin(cx: &mut TestAppContext) {
        use super::MachineItem::Session;

        let sessions = vec![listed("away", Some("/srv/other"))];
        let (workspace, mut cx, saved, _scratch, _received) =
            served_offering(cx, "closed-pin", sessions, &["closeUndo"]);
        // As `Workspace::new` does; the test's workspace is built without it.
        let _follow =
            cx.update(|_, cx| workspace.update(cx, |_, cx| Workspace::follow_machines(cx)));
        let machine = saved.fingerprint.clone();
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&machine, "/srv/app", cx);
                ws.machine_spaces.pin(
                    &machine,
                    Session("away".into()),
                    (&machine, Some("/srv/app")),
                );
            })
        });
        draw(&mut cx);
        cx.update(|_, cx| remote::close_session(&machine, "away", Some(300), cx))
            .unwrap();
        draw(&mut cx);
        assert_eq!(
            saved_pins(&workspace, &mut cx),
            [(Session("away".into()), Some("/srv/app".to_string()))]
        );
    }

    /// A machine that isn't connected when an agent is asked of it is said
    /// so in the interface's language; what its relay says stays as it is.
    #[gpui_kit::test]
    fn a_machine_away_is_said_in_the_interface_language(cx: &mut TestAppContext) {
        let (_workspace, mut cx, saved, _scratch, _received) = served(cx, "away-words", Vec::new());
        let machine = saved.fingerprint.clone();
        cx.update(|_, cx| {
            remote::reconnect(&machine, None, &pi_rpc::remote::plain::hello(), cx);
            crate::shared::language::use_for_test("es", cx);
            let why = remote::open_session(&machine, "/srv/app", cx).unwrap_err();
            assert_eq!(
                super::open_failure(&machine, why, cx),
                format!("{} no está conectada ahora mismo.", saved.name)
            );
            assert_eq!(
                super::open_failure(&machine, "broken pipe".into(), cx),
                "broken pipe"
            );
        });
    }

    use gpui_kit::component::WindowExt as _;

    // ── Session rows: rename, menu and close, as a local agent's row ─────

    /// Two sessions of one folder of `box`, so a row the first click moves
    /// has a neighbour that could take the second.
    fn two_sessions() -> Vec<SessionInfo> {
        ["first", "second"]
            .map(|id| SessionInfo {
                activity: Some(pi_rpc::remote::relay::Activity::Idle),
                ..listed(id, Some("/srv/x"))
            })
            .into()
    }

    const SECOND: &str = "sidebar-remote-session-0-0-1";

    fn center(
        cx: &mut VisualTestContext,
        selector: &'static str,
    ) -> gpui_kit::Point<gpui_kit::Pixels> {
        cx.debug_bounds(selector).expect(selector).center()
    }

    /// Press and release `button` at `position`, as click `click_count`.
    fn press(
        cx: &mut VisualTestContext,
        position: gpui_kit::Point<gpui_kit::Pixels>,
        button: gpui_kit::MouseButton,
        click_count: usize,
    ) {
        cx.simulate_event(gpui_kit::MouseDownEvent {
            button,
            position,
            modifiers: gpui_kit::Modifiers::none(),
            click_count,
            first_mouse: false,
        });
        cx.simulate_event(gpui_kit::MouseUpEvent {
            button,
            position,
            modifiers: gpui_kit::Modifiers::none(),
            click_count,
        });
        draw(cx);
    }

    /// Both clicks of a double click on `selector`, at the same place: the
    /// first may move the rows.
    fn double_click(cx: &mut VisualTestContext, selector: &'static str) {
        let position = center(cx, selector);
        press(cx, position, gpui_kit::MouseButton::Left, 1);
        press(cx, position, gpui_kit::MouseButton::Left, 2);
    }

    /// The session the tab being renamed follows.
    fn renaming(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<String> {
        workspace.read_with(cx, |ws, cx| {
            let pane = ws.renaming.as_ref()?.pane;
            let session = ws.panes.get(&pane)?.session.as_ref()?.read(cx);
            Some(session.remote_session()?.session.clone())
        })
    }

    /// The remote sessions the workspace's tabs follow.
    fn followed(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
        workspace.read_with(cx, |ws, cx| {
            ws.spaces[0]
                .tabs
                .iter()
                .flat_map(|tab| tab.leaves())
                .filter_map(|pane| ws.panes.get(&pane)?.session.as_ref())
                .filter_map(|view| Some(view.read(cx).remote_session()?.session.clone()))
                .collect()
        })
    }

    fn type_name(cx: &mut VisualTestContext, name: &str) {
        let select_all = if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        };
        cx.simulate_keystrokes(select_all);
        cx.simulate_input(name);
        cx.simulate_keystrokes("enter");
        draw(cx);
    }

    fn session_at(saved: &SavedMachine, id: &str) -> remote::SessionRef {
        remote::SessionRef {
            machine: saved.fingerprint.clone(),
            machine_name: saved.name.clone(),
            session: id.into(),
            title: id.into(),
        }
    }

    /// Open `id` of `box` as a tab, its agent's connection played by the
    /// test: what the tab sends arrives on the receiver.
    fn open_played(
        workspace: &Entity<Workspace>,
        saved: &SavedMachine,
        id: &str,
        cx: &mut VisualTestContext,
    ) -> (
        std::sync::mpsc::Receiver<serde_json::Value>,
        std::sync::Arc<pi_rpc::remote::RemoteSession>,
    ) {
        use std::io::BufRead as _;

        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let connection =
            pi_rpc::remote::Connection::plain(pi_rpc::remote::Stream::Unix(ours), "box".into())
                .unwrap();
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(theirs).lines() {
                let Ok(line) = line else { break };
                if let Ok(message) = serde_json::from_str(&line) {
                    let _ = sent.send(message);
                }
            }
        });
        let (session, _items) = pi_rpc::remote::RemoteSession::new(id);
        session.attach(std::sync::Arc::new(connection));
        let at = session_at(saved, id);
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.on_open_remote_session(&remote::OpenSession(at), window, cx);
                let pane = ws.focused_pane().unwrap();
                let view = ws.panes[&pane].session.clone().unwrap();
                view.update(cx, |view, _| view.attach_played(session.clone()));
            })
        });
        draw(cx);
        (received, session)
    }

    #[gpui_kit::test]
    fn double_click_renames_an_open_remote_session(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, _box) = served(cx, "rename-open", two_sessions());
        let (agent, _session) = open_played(&workspace, &saved, "second", &mut cx);
        double_click(&mut cx, SECOND);
        assert_eq!(renaming(&workspace, &mut cx).as_deref(), Some("second"));
        type_name(&mut cx, "Plan del sprint");

        let (request, _) = loop {
            let (request, before) = sent(&agent, "request");
            if request["command"]["type"] == "set_session_name" {
                break (request, before);
            }
        };
        assert_eq!(request["command"]["name"], "Plan del sprint");
        assert!(renaming(&workspace, &mut cx).is_none(), "Enter closes it");
        workspace.read_with(&cx, |ws, cx| {
            let tab = ws.spaces[0].tabs.len() - 1;
            assert_eq!(
                ws.all_tab_entries(0, cx)[tab].title,
                "Plan del sprint · box"
            );
        });
    }

    #[gpui_kit::test]
    fn double_click_on_a_listed_session_opens_it_and_renames_it(cx: &mut TestAppContext) {
        let (workspace, mut cx, _saved, _scratch, _box) =
            served(cx, "rename-listed", two_sessions());
        draw(&mut cx);
        double_click(&mut cx, SECOND);
        assert_eq!(followed(&workspace, &mut cx), ["second"]);
        assert_eq!(renaming(&workspace, &mut cx).as_deref(), Some("second"));
    }

    #[gpui_kit::test]
    fn a_single_click_on_a_session_only_opens_it(cx: &mut TestAppContext) {
        let (workspace, mut cx, _saved, _scratch, _box) =
            served(cx, "single-click", two_sessions());
        draw(&mut cx);
        let position = center(&mut cx, SECOND);
        press(&mut cx, position, gpui_kit::MouseButton::Left, 1);
        assert_eq!(followed(&workspace, &mut cx), ["second"]);
        assert!(renaming(&workspace, &mut cx).is_none());
    }

    #[gpui_kit::test]
    fn right_click_on_a_listed_session_offers_rename(cx: &mut TestAppContext) {
        let (workspace, mut cx, _saved, _scratch, _box) = served(cx, "menu-listed", two_sessions());
        draw(&mut cx);
        let position = center(&mut cx, SECOND);
        press(&mut cx, position, gpui_kit::MouseButton::Right, 1);
        // Pin, then Rename.
        cx.simulate_keystrokes("down down enter");
        draw(&mut cx);
        assert_eq!(followed(&workspace, &mut cx), ["second"]);
        assert_eq!(renaming(&workspace, &mut cx).as_deref(), Some("second"));
    }

    #[gpui_kit::test]
    fn right_click_on_an_open_session_opens_its_tabs_menu(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, _box) = served(cx, "menu-open", two_sessions());
        let _agent = open_played(&workspace, &saved, "second", &mut cx);
        let position = center(&mut cx, SECOND);
        press(&mut cx, position, gpui_kit::MouseButton::Right, 1);
        cx.simulate_keystrokes("down enter");
        draw(&mut cx);
        workspace.read_with(&cx, |ws, _| {
            assert_eq!(ws.spaces[0].tabs.iter().filter(|tab| tab.pinned).count(), 1);
        });
    }

    fn close_row(cx: &mut VisualTestContext, button: &'static str) {
        let row = center(cx, SECOND);
        cx.simulate_mouse_move(row, None, gpui_kit::Modifiers::none());
        draw(cx);
        let close = center(cx, button);
        press(cx, close, gpui_kit::MouseButton::Left, 1);
    }

    fn working_sessions() -> Vec<SessionInfo> {
        let mut sessions = two_sessions();
        sessions[1].activity = Some(pi_rpc::remote::relay::Activity::Working);
        sessions
    }

    #[gpui_kit::test]
    fn closing_a_listed_working_session_asks_first(cx: &mut TestAppContext) {
        let (_workspace, mut cx, saved, _scratch, received) =
            served(cx, "close-working", working_sessions());
        draw(&mut cx);
        close_row(&mut cx, "sidebar-close-remote-session-0-0-1");
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        let before = sent_until_now(&saved.fingerprint, &received, &mut cx);
        assert!(before.iter().all(|m| m["type"] != "close"), "{before:?}");
    }

    #[gpui_kit::test]
    fn closing_a_listed_idle_session_ends_it_at_once(cx: &mut TestAppContext) {
        let (_workspace, mut cx, saved, _scratch, received) =
            served(cx, "close-idle", two_sessions());
        draw(&mut cx);
        close_row(&mut cx, "sidebar-close-remote-session-0-0-1");
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
        let before = sent_until_now(&saved.fingerprint, &received, &mut cx);
        assert!(
            before
                .iter()
                .any(|m| m["type"] == "close" && m["session"] == "second"),
            "{before:?}"
        );
    }

    /// A server that offers no undo: its tab asks before closing, and so
    /// does the row's × of a session open as a tab.
    #[gpui_kit::test]
    fn closing_an_open_session_from_its_row_closes_it_as_its_tab(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, received) =
            served(cx, "close-open", two_sessions());
        let _agent = open_played(&workspace, &saved, "second", &mut cx);
        close_row(&mut cx, "sidebar-close-tab-0-0");
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert_eq!(followed(&workspace, &mut cx), ["second"]);
        let before = sent_until_now(&saved.fingerprint, &received, &mut cx);
        assert!(before.iter().all(|m| m["type"] != "close"), "{before:?}");
    }

    #[gpui_kit::test]
    fn an_open_sessions_row_still_drags_onto_a_machine_workspace(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, _box) = served(cx, "drag-open", two_sessions());
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/other", cx)
            })
        });
        let _agent = open_played(&workspace, &saved, "second", &mut cx);
        drag(&mut cx, SECOND, "machine-workspace-0-0");
        assert!(cx.debug_bounds("sidebar-remote-session-0-w0-0").is_some());
        assert!(cx.debug_bounds(SECOND).is_none(), "it left its folder");
    }

    /// Split with another pane focused, the tab lists under its workspace:
    /// the session's row has no tab of its own, and its × closes only the
    /// pane that follows it, as remembered for its tab.
    #[gpui_kit::test]
    fn closing_a_session_split_into_another_tab_closes_only_its_pane(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, _box) = served(cx, "split", two_sessions());
        let _agent = open_played(&workspace, &saved, "second", &mut cx);
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                let what = (
                    crate::shared::pane::PaneKind::Terminal,
                    std::env::temp_dir(),
                );
                ws.split(
                    crate::shared::pane::SplitAxis::Horizontal,
                    Some(what),
                    false,
                    window,
                    cx,
                );
            })
        });
        cx.update(|_, cx| {
            cx.set_global(super::super::super::remote_close::Choice(
                gentle_core::remote_tab_close::RemoteTabClose::Leave,
            ))
        });
        draw(&mut cx);
        // The remembered answer applies, as closing its tab would.
        close_row(&mut cx, "sidebar-close-remote-session-0-0-1");
        draw(&mut cx);
        assert!(followed(&workspace, &mut cx).is_empty());
        workspace.read_with(&cx, |ws, _| {
            assert_eq!(ws.spaces[0].tabs.last().unwrap().state.len(), 1);
        });
    }

    // ── Terminals, split tabs and the keyboard ───────────────────────────

    fn selector(name: String) -> &'static str {
        name.leak()
    }

    #[gpui_kit::test]
    fn an_open_split_session_row_shows_its_count_ring_bar_and_panes(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, _box) = served(cx, "extras", two_sessions());
        let _agent = open_played(&workspace, &saved, "second", &mut cx);
        let id = cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                let agent = ws.focused_pane().unwrap();
                ws.split(
                    crate::shared::pane::SplitAxis::Horizontal,
                    Some((
                        crate::shared::pane::PaneKind::Terminal,
                        std::env::temp_dir(),
                    )),
                    false,
                    window,
                    cx,
                );
                ws.focus_pane(agent, window, cx);
                crate::features::session::todo_style::set_test_tab_progress(true, cx);
                let view = ws.panes[&agent].session.clone().unwrap();
                view.update(cx, |view, cx| {
                    let task = gentle_core::tools::TodoTask {
                        title: "one".into(),
                        status: "done".into(),
                        note: None,
                    };
                    view.apply_todo(vec![task], cx);
                });
                ws.refresh_titles(cx);
                cx.notify();
                ws.spaces[0].tabs[ws.spaces[0].active].id
            })
        });
        draw(&mut cx);
        for name in [
            format!("sidebar-tab-panes-{id}"),
            format!("sidebar-tab-todo-{id}"),
            format!("sidebar-tab-active-{id}"),
            format!("sidebar-split-{id}-0"),
            format!("sidebar-split-{id}-1"),
        ] {
            let name = selector(name);
            assert!(cx.debug_bounds(name).is_some(), "no {name}");
        }
    }

    fn browse(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
        draw(cx);
        cx.update(|window, cx| {
            crate::features::workspace::sidebars::bind_keys(cx);
            workspace.update(cx, |ws, cx| {
                ws.on_browse_tabs(&crate::features::workspace::BrowseTabs, window, cx)
            })
        });
        draw(cx);
    }

    fn two_folders() -> Vec<SessionInfo> {
        vec![
            listed("first", Some("/srv/a")),
            listed("second", Some("/srv/b")),
        ]
    }

    #[gpui_kit::test]
    fn the_keyboard_walks_machine_rows_and_opens_one(cx: &mut TestAppContext) {
        let (workspace, mut cx, _saved, _scratch, _box) = served(cx, "keys", two_folders());
        browse(&workspace, &mut cx);
        cx.simulate_keystrokes("down enter");
        draw(&mut cx);
        assert_eq!(followed(&workspace, &mut cx), ["second"]);
    }

    #[gpui_kit::test]
    fn the_keyboard_skips_folded_rows(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, _box) = served(cx, "keys-fold", two_folders());
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.remote_closed
                    .insert(format!("{}\u{1}/srv/a", saved.fingerprint));
                cx.notify();
            })
        });
        browse(&workspace, &mut cx);
        cx.simulate_keystrokes("enter");
        draw(&mut cx);
        assert_eq!(followed(&workspace, &mut cx), ["second"]);
    }

    #[gpui_kit::test]
    fn the_keyboard_skips_a_folded_machine(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, _box) = served(cx, "keys-machine", two_folders());
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.fold_machines(std::slice::from_ref(&saved.fingerprint), true, cx)
            })
        });
        browse(&workspace, &mut cx);
        cx.simulate_keystrokes("down enter");
        draw(&mut cx);
        assert!(followed(&workspace, &mut cx).is_empty());
    }

    #[gpui_kit::test]
    fn the_keyboard_skips_rows_a_search_hides(cx: &mut TestAppContext) {
        let (workspace, mut cx, _saved, _scratch, _box) = served(cx, "keys-search", two_folders());
        cx.update(|window, cx| {
            let search = workspace.read(cx).tab_search.clone();
            search.update(cx, |state, cx| state.set_value("second", window, cx));
        });
        browse(&workspace, &mut cx);
        cx.simulate_keystrokes("enter");
        draw(&mut cx);
        assert_eq!(followed(&workspace, &mut cx), ["second"]);
    }

    fn a_menu_is_open(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
        workspace.read_with(cx, |ws, _| ws.menu_open("tab-menu"))
    }

    #[gpui_kit::test]
    fn a_listed_terminal_row_has_a_menu(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, _box) =
            served_with(cx, "shell-menu", Vec::new(), true);
        cx.update(|_, cx| {
            remote::set_terminal_list(
                &saved.fingerprint,
                vec![remote::TerminalInfo {
                    terminal: "shell".into(),
                    cwd: "/srv/x".into(),
                }],
                cx,
            )
        });
        draw(&mut cx);
        let position = center(&mut cx, "detached-relay-terminal");
        press(&mut cx, position, gpui_kit::MouseButton::Right, 1);
        assert!(a_menu_is_open(&workspace, &mut cx));
    }

    #[gpui_kit::test]
    fn an_open_terminal_row_is_its_tabs_row(cx: &mut TestAppContext) {
        use super::super::machines::launcher_tests::relay_pair;

        cx.executor().allow_parking();
        let (workspace, mut cx, saved, _scratch, _box) =
            served_with(cx, "shell-tab", Vec::new(), true);
        let (shell, _peer) = relay_pair();
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.show_relay_terminal(
                    saved.fingerprint.clone(),
                    "Relay shell".into(),
                    remote::RelayTerminal::for_test(shell, "shell"),
                    None,
                    window,
                    cx,
                );
            })
        });
        draw(&mut cx);
        assert!(cx.debug_bounds("sidebar-machine-tab-0-0").is_some());
        let position = center(&mut cx, "open-relay-terminal");
        press(&mut cx, position, gpui_kit::MouseButton::Right, 1);
        assert!(a_menu_is_open(&workspace, &mut cx));
    }

    #[gpui_kit::test]
    fn right_click_renames_this_machines_detached_session(cx: &mut TestAppContext) {
        let (workspace, mut cx, _saved, scratch, _box) = served(cx, "here-rename", Vec::new());
        let (ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let here =
            pi_rpc::remote::Connection::plain(pi_rpc::remote::Stream::Unix(ours), "here".into())
                .unwrap();
        let sessions = vec![listed("mine", Some(&scratch.0.to_string_lossy()))];
        cx.update(|_, cx| {
            remote::serve_this_machine(here, sessions, cx);
            workspace.update(cx, |ws, cx| {
                ws.spaces[0].sidebar_expanded = true;
                cx.notify();
            })
        });
        draw(&mut cx);
        let position = center(&mut cx, "sidebar-remote-session-here-mine");
        press(&mut cx, position, gpui_kit::MouseButton::Right, 1);
        // Pin, then Rename.
        cx.simulate_keystrokes("down down enter");
        draw(&mut cx);
        workspace.read_with(&cx, |ws, cx| {
            let pane = ws.renaming.as_ref().expect("no name field").pane;
            let session = ws.panes[&pane].session.as_ref().unwrap().read(cx);
            assert_eq!(session.served(), Some("mine"));
        });
    }

    // ── Folder groups and the workspace header ───────────────────────────

    #[gpui_kit::test]
    fn folding_a_folder_group_is_saved(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, _box) = served(cx, "fold-save", two_folders());
        draw(&mut cx);
        let folder = center(&mut cx, "machine-folder-0-0");
        press(&mut cx, folder, gpui_kit::MouseButton::Left, 1);
        workspace.read_with(&cx, |ws, cx| {
            assert_eq!(
                ws.snapshot(cx).closed_machine_folders,
                [format!("{}\u{1}/srv/a", saved.fingerprint)]
            );
        });
    }

    fn pick_add_as_workspace(
        open: &'static str,
        button: gpui_kit::MouseButton,
        cx: &mut TestAppContext,
    ) {
        let (workspace, mut cx, saved, _scratch, _box) = served(cx, open, two_folders());
        draw(&mut cx);
        let row = center(&mut cx, "machine-folder-0-0");
        cx.simulate_mouse_move(row, None, gpui_kit::Modifiers::none());
        draw(&mut cx);
        let at = center(&mut cx, open);
        press(&mut cx, at, button, 1);
        cx.simulate_keystrokes("down enter");
        draw(&mut cx);
        workspace.read_with(&cx, |ws, _| {
            assert!(
                ws.machine_spaces
                    .find(&saved.fingerprint, "/srv/a")
                    .is_some()
            );
        });
    }

    #[gpui_kit::test]
    fn right_click_on_a_folder_group_adds_it_as_a_workspace(cx: &mut TestAppContext) {
        pick_add_as_workspace("machine-folder-0-0", gpui_kit::MouseButton::Right, cx);
    }

    #[gpui_kit::test]
    fn a_folder_groups_menu_button_adds_it_as_a_workspace(cx: &mut TestAppContext) {
        pick_add_as_workspace("machine-folder-menu-0-0", gpui_kit::MouseButton::Left, cx);
    }

    #[gpui_kit::test]
    fn a_machine_workspace_header_shows_its_agents_activity(cx: &mut TestAppContext) {
        let sessions = vec![
            SessionInfo {
                activity: Some(pi_rpc::remote::relay::Activity::Working),
                ..listed("busy", Some("/srv/busy"))
            },
            listed("idle", Some("/srv/idle")),
        ];
        let (workspace, mut cx, saved, _scratch, _box) = served(cx, "dot", sessions);
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/busy", cx);
                ws.add_machine_space(&saved.fingerprint, "/srv/idle", cx);
            })
        });
        draw(&mut cx);
        assert!(cx.debug_bounds("machine-workspace-dot-0-0").is_some());
        assert!(cx.debug_bounds("machine-workspace-dot-0-1").is_none());
    }

    // ── Selection and order, as local tab rows ───────────────────────────

    fn modified(cx: &mut VisualTestContext, at: &'static str, modifiers: gpui_kit::Modifiers) {
        let position = center(cx, at);
        cx.simulate_event(gpui_kit::MouseDownEvent {
            button: gpui_kit::MouseButton::Left,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        });
        cx.simulate_event(gpui_kit::MouseUpEvent {
            button: gpui_kit::MouseButton::Left,
            position,
            modifiers,
            click_count: 1,
        });
        draw(cx);
    }

    /// ⌘ or Ctrl click.
    fn toggle(cx: &mut VisualTestContext, at: &'static str) {
        let secondary = cx.update(|_, cx| gpui_kit::Modifiers::secondary_key(cx));
        modified(cx, at, secondary);
    }

    const FIRST: &str = "sidebar-remote-session-0-0-0";

    fn selected(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> usize {
        workspace.read_with(cx, |ws, _| {
            ws.tab_selection.as_ref().map_or(0, |s| s.selected.len())
        })
    }

    #[gpui_kit::test]
    fn modified_clicks_select_machine_rows_without_opening_them(cx: &mut TestAppContext) {
        let (workspace, mut cx, _saved, _scratch, _box) = served(cx, "select", two_sessions());
        draw(&mut cx);
        toggle(&mut cx, FIRST);
        toggle(&mut cx, SECOND);
        assert_eq!(selected(&workspace, &mut cx), 2);
        toggle(&mut cx, SECOND);
        assert_eq!(selected(&workspace, &mut cx), 1);
        modified(&mut cx, FIRST, gpui_kit::Modifiers::shift());
        assert!(followed(&workspace, &mut cx).is_empty());
    }

    #[gpui_kit::test]
    fn closing_several_asks_while_one_is_working(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, received) =
            served(cx, "close-many", working_sessions());
        draw(&mut cx);
        toggle(&mut cx, FIRST);
        modified(&mut cx, SECOND, gpui_kit::Modifiers::shift());
        assert_eq!(selected(&workspace, &mut cx), 2);
        let position = center(&mut cx, SECOND);
        press(&mut cx, position, gpui_kit::MouseButton::Right, 1);
        // Pin both, then Close both.
        cx.simulate_keystrokes("down down enter");
        draw(&mut cx);
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        let before = sent_until_now(&saved.fingerprint, &received, &mut cx);
        assert!(before.iter().all(|m| m["type"] != "close"), "{before:?}");
    }

    #[gpui_kit::test]
    fn closing_several_idle_sessions_ends_each(cx: &mut TestAppContext) {
        let (_workspace, mut cx, saved, _scratch, received) =
            served(cx, "close-idle-many", two_sessions());
        draw(&mut cx);
        toggle(&mut cx, FIRST);
        toggle(&mut cx, SECOND);
        let position = center(&mut cx, SECOND);
        press(&mut cx, position, gpui_kit::MouseButton::Right, 1);
        cx.simulate_keystrokes("down down enter");
        draw(&mut cx);
        let before = sent_until_now(&saved.fingerprint, &received, &mut cx);
        let closed = before.iter().filter(|m| m["type"] == "close").count();
        assert_eq!(closed, 2, "{before:?}");
    }

    #[gpui_kit::test]
    fn a_range_mixes_local_tabs_and_machine_rows_and_pins_them(cx: &mut TestAppContext) {
        let (workspace, mut cx, _saved, _scratch, _box) = served(cx, "mixed", two_sessions());
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.spaces[0].sidebar_expanded = true;
                let root = ws.spaces[0].root.clone();
                ws.open_tab(
                    crate::shared::pane::PaneKind::Terminal,
                    root,
                    None,
                    None,
                    window,
                    cx,
                );
            })
        });
        draw(&mut cx);
        let local = center(&mut cx, "sidebar-tab-0-0");
        press(&mut cx, local, gpui_kit::MouseButton::Left, 1);
        modified(&mut cx, SECOND, gpui_kit::Modifiers::shift());
        assert_eq!(selected(&workspace, &mut cx), 3);
        let position = center(&mut cx, SECOND);
        press(&mut cx, position, gpui_kit::MouseButton::Right, 1);
        cx.simulate_keystrokes("down enter");
        draw(&mut cx);
        workspace.read_with(&cx, |ws, _| {
            assert_eq!(ws.spaces[0].tabs.len(), 3);
            assert!(ws.spaces[0].tabs.iter().all(|tab| tab.pinned));
        });
    }

    #[gpui_kit::test]
    fn a_selection_with_a_listed_shell_cannot_pin(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, _box) =
            served_with(cx, "cant-pin", working_sessions(), true);
        cx.update(|_, cx| {
            remote::set_terminal_list(
                &saved.fingerprint,
                vec![remote::TerminalInfo {
                    terminal: "shell".into(),
                    cwd: "/srv/x".into(),
                }],
                cx,
            )
        });
        draw(&mut cx);
        toggle(&mut cx, SECOND);
        toggle(&mut cx, "detached-relay-terminal");
        let position = center(&mut cx, SECOND);
        press(&mut cx, position, gpui_kit::MouseButton::Right, 1);
        // Pin is disabled, so the first item that can be picked is Close,
        // which asks first: a session is working.
        cx.simulate_keystrokes("down enter");
        draw(&mut cx);
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert!(
            followed(&workspace, &mut cx).is_empty(),
            "nothing was pinned"
        );
    }

    fn above(cx: &mut VisualTestContext, a: &'static str, b: &'static str) -> bool {
        center(cx, a).y < center(cx, b).y
    }

    /// The order saved for `box`, as session ids.
    fn saved_order(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
        workspace.read_with(cx, |ws, cx| {
            ws.snapshot(cx)
                .machine_orders
                .iter()
                .flat_map(|order| order.items.iter())
                .map(|item| match item {
                    super::MachineItem::Session(id) | super::MachineItem::Terminal(id) => {
                        id.clone()
                    }
                })
                .collect()
        })
    }

    #[gpui_kit::test]
    fn move_down_reorders_a_folder_groups_rows(cx: &mut TestAppContext) {
        let (workspace, mut cx, _saved, _scratch, _box) = served(cx, "move", two_sessions());
        draw(&mut cx);
        let position = center(&mut cx, FIRST);
        press(&mut cx, position, gpui_kit::MouseButton::Right, 1);
        // Pin, Rename, Move down (Move up is disabled on the first).
        cx.simulate_keystrokes("down down down enter");
        draw(&mut cx);
        assert_eq!(saved_order(&workspace, &mut cx), ["second", "first"]);
        // The rows keep their keys by position: the first is now "second".
        browse(&workspace, &mut cx);
        cx.simulate_keystrokes("enter");
        draw(&mut cx);
        assert_eq!(followed(&workspace, &mut cx), ["second"]);
    }

    #[gpui_kit::test]
    fn dragging_a_row_onto_another_reorders_a_machine_workspaces_rows(cx: &mut TestAppContext) {
        let sessions = vec![
            listed("first", Some("/srv/app")),
            listed("second", Some("/srv/app")),
        ];
        let (workspace, mut cx, saved, _scratch, _box) = served(cx, "drag-order", sessions);
        cx.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add_machine_space(&saved.fingerprint, "/srv/app", cx)
            })
        });
        drag(
            &mut cx,
            "sidebar-remote-session-0-w0-1",
            "sidebar-remote-session-0-w0-0",
        );
        assert_eq!(saved_order(&workspace, &mut cx), ["second", "first"]);
        assert!(above(
            &mut cx,
            "sidebar-remote-session-0-w0-0",
            "sidebar-remote-session-0-w0-1"
        ));
    }

    // ── Closing a selection never ends an agent without saying so ────────

    use gentle_core::remote_tab_close::RemoteTabClose as CloseChoice;

    fn remember(cx: &mut VisualTestContext, choice: CloseChoice) {
        cx.update(|_, cx| {
            cx.set_global(super::super::super::remote_close::Choice(choice));
        });
    }

    fn dialog(cx: &mut VisualTestContext) -> bool {
        cx.update(|window, cx| window.has_active_dialog(cx))
    }

    /// The Leave running / End question is what is up.
    fn asking(cx: &mut VisualTestContext) -> bool {
        dialog(cx) && cx.debug_bounds("remote-close-end").is_some()
    }

    fn answer(cx: &mut VisualTestContext, button: &'static str) {
        let at = center(cx, button);
        cx.simulate_click(at, gpui_kit::Modifiers::none());
        draw(cx);
        assert!(!dialog(cx), "a second dialog followed the answer");
    }

    /// The sessions `box` was sent a `close` for, until now.
    fn closed_ids(
        saved: &SavedMachine,
        received: &std::sync::mpsc::Receiver<serde_json::Value>,
        cx: &mut VisualTestContext,
    ) -> Vec<String> {
        let mut ids: Vec<String> = sent_until_now(&saved.fingerprint, received, cx)
            .into_iter()
            .filter(|m| m["type"] == "close")
            .map(|m| m["session"].as_str().unwrap().to_owned())
            .collect();
        ids.sort();
        ids
    }

    /// Select both rows and pick Close in their menu.
    fn close_both(cx: &mut VisualTestContext) {
        draw(cx);
        toggle(cx, FIRST);
        toggle(cx, SECOND);
        pick_close(cx);
    }

    fn pick_close(cx: &mut VisualTestContext) {
        let at = center(cx, SECOND);
        press(cx, at, gpui_kit::MouseButton::Right, 1);
        cx.simulate_keystrokes("down down enter");
        draw(cx);
    }

    /// Two listed rows, one working: the answer to the one question.
    fn listed_selection(cx: &mut TestAppContext, name: &str, button: &'static str) -> Vec<String> {
        let (_workspace, mut cx, saved, _scratch, received) = served(cx, name, working_sessions());
        close_both(&mut cx);
        assert!(asking(&mut cx));
        assert!(closed_ids(&saved, &received, &mut cx).is_empty());
        answer(&mut cx, button);
        closed_ids(&saved, &received, &mut cx)
    }

    #[gpui_kit::test]
    fn ending_a_listed_selection_ends_each(cx: &mut TestAppContext) {
        let ids = listed_selection(cx, "sel-end", "remote-close-end");
        assert_eq!(ids, ["first", "second"]);
    }

    #[gpui_kit::test]
    fn leaving_a_listed_selection_sends_nothing(cx: &mut TestAppContext) {
        assert!(listed_selection(cx, "sel-leave", "remote-close-leave").is_empty());
    }

    #[gpui_kit::test]
    fn cancelling_a_listed_selection_sends_nothing(cx: &mut TestAppContext) {
        assert!(listed_selection(cx, "sel-cancel", "remote-close-cancel").is_empty());
    }

    fn remembered(cx: &mut TestAppContext, name: &str, choice: CloseChoice) -> Vec<String> {
        let (_workspace, mut cx, saved, _scratch, received) = served(cx, name, working_sessions());
        remember(&mut cx, choice);
        close_both(&mut cx);
        assert!(!dialog(&mut cx));
        closed_ids(&saved, &received, &mut cx)
    }

    #[gpui_kit::test]
    fn a_remembered_leave_keeps_listed_sessions_without_a_dialog(cx: &mut TestAppContext) {
        assert!(remembered(cx, "sel-kept", CloseChoice::Leave).is_empty());
    }

    #[gpui_kit::test]
    fn a_remembered_end_ends_listed_sessions_without_a_dialog(cx: &mut TestAppContext) {
        let ids = remembered(cx, "sel-ended", CloseChoice::End);
        assert_eq!(ids, ["first", "second"]);
    }

    /// Both sessions open as tabs of a server with no undo, and selected.
    fn open_selection(
        cx: &mut TestAppContext,
        name: &str,
        choice: CloseChoice,
    ) -> (
        Entity<Workspace>,
        VisualTestContext,
        SavedMachine,
        Scratch,
        std::sync::mpsc::Receiver<serde_json::Value>,
        impl Sized,
    ) {
        let (workspace, mut cx, saved, scratch, received) = served(cx, name, two_sessions());
        remember(&mut cx, choice);
        let agents = (
            open_played(&workspace, &saved, "first", &mut cx),
            open_played(&workspace, &saved, "second", &mut cx),
        );
        (workspace, cx, saved, scratch, received, agents)
    }

    /// Close the two open tabs' rows; `button` answers the question.
    fn close_open(
        cx: &mut TestAppContext,
        name: &str,
        button: &'static str,
    ) -> (Vec<String>, Vec<String>) {
        let (workspace, mut cx, saved, _scratch, received, _agents) =
            open_selection(cx, name, CloseChoice::Ask);
        close_both(&mut cx);
        assert!(asking(&mut cx));
        assert!(closed_ids(&saved, &received, &mut cx).is_empty());
        answer(&mut cx, button);
        let mut open = followed(&workspace, &mut cx);
        open.sort();
        (open, closed_ids(&saved, &received, &mut cx))
    }

    #[gpui_kit::test]
    fn ending_open_selected_tabs_ends_their_agents(cx: &mut TestAppContext) {
        let (open, ids) = close_open(cx, "open-end", "remote-close-end");
        assert!(open.is_empty(), "{open:?}");
        assert_eq!(ids, ["first", "second"]);
    }

    #[gpui_kit::test]
    fn leaving_open_selected_tabs_detaches_them(cx: &mut TestAppContext) {
        let (open, ids) = close_open(cx, "open-leave", "remote-close-leave");
        assert!(open.is_empty(), "{open:?}");
        assert!(ids.is_empty(), "{ids:?}");
    }

    #[gpui_kit::test]
    fn cancelling_open_selected_tabs_closes_nothing(cx: &mut TestAppContext) {
        let (open, ids) = close_open(cx, "open-cancel", "remote-close-cancel");
        assert_eq!(open, ["first", "second"]);
        assert!(ids.is_empty(), "{ids:?}");
    }

    fn remembered_open(cx: &mut TestAppContext, name: &str, choice: CloseChoice) -> Vec<String> {
        let (workspace, mut cx, saved, _scratch, received, _agents) =
            open_selection(cx, name, choice);
        close_both(&mut cx);
        assert!(!dialog(&mut cx));
        assert!(followed(&workspace, &mut cx).is_empty());
        closed_ids(&saved, &received, &mut cx)
    }

    #[gpui_kit::test]
    fn a_remembered_leave_detaches_open_selected_tabs(cx: &mut TestAppContext) {
        assert!(remembered_open(cx, "open-kept", CloseChoice::Leave).is_empty());
    }

    #[gpui_kit::test]
    fn a_remembered_end_ends_open_selected_tabs(cx: &mut TestAppContext) {
        let ids = remembered_open(cx, "open-ended", CloseChoice::End);
        assert_eq!(ids, ["first", "second"]);
    }

    /// The tab menu's own selection (no machine row in hand) asks too.
    #[gpui_kit::test]
    fn closing_selected_remote_tabs_from_the_tab_menu_asks(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, received, _agents) =
            open_selection(cx, "tab-menu", CloseChoice::Ask);
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                let ids = ws.spaces[0].tabs.iter().map(|tab| tab.id).collect();
                ws.close_selected_tabs(0, ids, window, cx);
            })
        });
        draw(&mut cx);
        assert!(asking(&mut cx));
        assert!(closed_ids(&saved, &received, &mut cx).is_empty());
        answer(&mut cx, "remote-close-cancel");
        assert_eq!(followed(&workspace, &mut cx).len(), 2);
    }

    /// One open tab and one listed working session, in one question.
    fn close_mixed(cx: &mut TestAppContext, name: &str, button: &'static str) -> Vec<String> {
        let (workspace, mut cx, saved, _scratch, received) = served(cx, name, working_sessions());
        let _agent = open_played(&workspace, &saved, "first", &mut cx);
        close_both(&mut cx);
        assert!(asking(&mut cx));
        assert!(closed_ids(&saved, &received, &mut cx).is_empty());
        answer(&mut cx, button);
        closed_ids(&saved, &received, &mut cx)
    }

    #[gpui_kit::test]
    fn ending_a_mixed_selection_ends_both(cx: &mut TestAppContext) {
        let ids = close_mixed(cx, "mixed-end", "remote-close-end");
        assert_eq!(ids, ["first", "second"]);
    }

    #[gpui_kit::test]
    fn leaving_a_mixed_selection_ends_neither(cx: &mut TestAppContext) {
        assert!(close_mixed(cx, "mixed-leave", "remote-close-leave").is_empty());
    }

    // ── The status is read when the action runs ──────────────────────────

    fn lists(cx: &mut VisualTestContext, saved: &SavedMachine, sessions: Vec<SessionInfo>) {
        cx.update(|_, cx| remote::set_session_list(&saved.fingerprint, sessions, cx));
    }

    /// The × as drawn while idle, pressed after the session started working.
    #[gpui_kit::test]
    fn a_session_working_since_it_was_drawn_is_asked_about(cx: &mut TestAppContext) {
        let (_workspace, mut cx, saved, _scratch, received) =
            served(cx, "late-row", two_sessions());
        draw(&mut cx);
        let row = center(&mut cx, SECOND);
        cx.simulate_mouse_move(row, None, gpui_kit::Modifiers::none());
        draw(&mut cx);
        let close = center(&mut cx, "sidebar-close-remote-session-0-0-1");
        lists(&mut cx, &saved, working_sessions());
        cx.simulate_click(close, gpui_kit::Modifiers::none());
        draw(&mut cx);
        assert!(asking(&mut cx));
        assert!(closed_ids(&saved, &received, &mut cx).is_empty());
    }

    #[gpui_kit::test]
    fn a_session_working_since_its_menu_opened_is_asked_about(cx: &mut TestAppContext) {
        let (_workspace, mut cx, saved, _scratch, received) =
            served(cx, "late-menu", two_sessions());
        draw(&mut cx);
        let row = center(&mut cx, SECOND);
        press(&mut cx, row, gpui_kit::MouseButton::Right, 1);
        lists(&mut cx, &saved, working_sessions());
        // Pin, Rename, Move up, End session.
        cx.simulate_keystrokes("down down down down enter");
        draw(&mut cx);
        assert!(asking(&mut cx));
        assert!(closed_ids(&saved, &received, &mut cx).is_empty());
    }

    #[gpui_kit::test]
    fn a_session_working_since_the_selection_menu_opened_is_asked_about(cx: &mut TestAppContext) {
        let (_workspace, mut cx, saved, _scratch, received) =
            served(cx, "late-selection", two_sessions());
        draw(&mut cx);
        toggle(&mut cx, FIRST);
        toggle(&mut cx, SECOND);
        let row = center(&mut cx, SECOND);
        press(&mut cx, row, gpui_kit::MouseButton::Right, 1);
        lists(&mut cx, &saved, working_sessions());
        cx.simulate_keystrokes("down down enter");
        draw(&mut cx);
        assert!(asking(&mut cx));
        assert!(closed_ids(&saved, &received, &mut cx).is_empty());
    }

    /// Gone from the list, or listed without saying what it does.
    #[gpui_kit::test]
    fn a_session_of_unknown_status_is_asked_about(cx: &mut TestAppContext) {
        let (_workspace, mut cx, saved, _scratch, received) = served(
            cx,
            "unknown",
            vec![
                listed("first", Some("/srv/x")),
                listed("second", Some("/srv/x")),
            ],
        );
        draw(&mut cx);
        close_row(&mut cx, "sidebar-close-remote-session-0-0-1");
        assert!(asking(&mut cx));
        assert!(closed_ids(&saved, &received, &mut cx).is_empty());
    }

    /// Every tab's panes are at work.
    fn all_working(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
        cx.update(|_, cx| {
            workspace.update(cx, |ws, _| {
                let panes: Vec<_> = ws.spaces[0]
                    .tabs
                    .iter()
                    .flat_map(|tab| tab.leaves())
                    .collect();
                for pane in panes {
                    ws.panes.get_mut(&pane).unwrap().running = true;
                }
            })
        });
    }

    /// A working local tab beside a working listed session.
    fn local_and_listed(
        cx: &mut TestAppContext,
        name: &str,
        choice: CloseChoice,
    ) -> (
        Entity<Workspace>,
        VisualTestContext,
        SavedMachine,
        Scratch,
        std::sync::mpsc::Receiver<serde_json::Value>,
    ) {
        let (workspace, mut cx, saved, scratch, received) = served(cx, name, working_sessions());
        remember(&mut cx, choice);
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.spaces[0].sidebar_expanded = true;
                let root = ws.spaces[0].root.clone();
                let kind = crate::shared::pane::PaneKind::Terminal;
                ws.open_tab(kind, root, None, None, window, cx);
            })
        });
        draw(&mut cx);
        all_working(&workspace, &mut cx);
        let local = center(&mut cx, "sidebar-tab-0-0");
        press(&mut cx, local, gpui_kit::MouseButton::Left, 1);
        modified(&mut cx, SECOND, gpui_kit::Modifiers::shift());
        pick_close(&mut cx);
        (workspace, cx, saved, scratch, received)
    }

    fn tab_count(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> usize {
        workspace.read_with(cx, |ws, _| ws.spaces[0].tabs.len())
    }

    /// One question, with the local warning in it; cancelling leaves both.
    #[gpui_kit::test]
    fn a_local_tab_and_a_remote_agent_close_from_one_dialog(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, received) =
            local_and_listed(cx, "one-dialog", CloseChoice::Ask);
        let tabs = tab_count(&workspace, &mut cx);
        assert!(asking(&mut cx));
        let title = workspace.read_with(&cx, |ws, _| {
            let pane = ws.spaces[0].tabs[0].leaves()[0];
            ws.panes[&pane].title.clone()
        });
        let warning = cx.update(|_, cx| {
            super::super::super::panes::close_warnings(&[], std::slice::from_ref(&title), cx)
        });
        assert!(warning.contains(title.as_ref()), "{warning}");
        let shown: &'static str = format!("remote-close-warnings: {warning}").leak();
        assert!(cx.debug_bounds(shown).is_some(), "{shown}");
        answer(&mut cx, "remote-close-cancel");
        assert_eq!(tab_count(&workspace, &mut cx), tabs);
        assert!(closed_ids(&saved, &received, &mut cx).is_empty());
    }

    /// A remembered answer keeps the local "Close anyway?", and cancelling
    /// it ends nothing anywhere.
    #[gpui_kit::test]
    fn a_remembered_end_still_waits_for_the_local_confirmation(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, received) =
            local_and_listed(cx, "local-confirm", CloseChoice::End);
        let tabs = tab_count(&workspace, &mut cx);
        assert!(dialog(&mut cx) && !asking(&mut cx));
        cx.simulate_keystrokes("escape");
        draw(&mut cx);
        assert!(!dialog(&mut cx));
        assert_eq!(tab_count(&workspace, &mut cx), tabs);
        assert!(closed_ids(&saved, &received, &mut cx).is_empty());
    }

    // ── A local workspace's menu ─────────────────────────────────────────

    /// Open the first workspace's menu as `from` the sidebar row or the
    /// chip, pick with `keys`, and say the kinds of its tabs after, and
    /// whether a dialog or an overlay came up.
    fn local_menu(
        cx: &mut TestAppContext,
        name: &str,
        sidebar: bool,
        spaces: usize,
        keys: &str,
    ) -> (Vec<crate::shared::pane::PaneKind>, bool, bool) {
        use super::super::super::menu::WorkspaceMenuSource as From;
        let (workspace, mut cx, _saved, scratch, _box) = served(cx, name, two_sessions());
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                for n in 1..spaces {
                    ws.spaces
                        .push(Space::new(format!("other-{n}"), scratch.0.clone()));
                }
                let from = if sidebar {
                    From::SidebarRow
                } else {
                    From::Chip
                };
                let at = gpui_kit::point(gpui_kit::px(40.), gpui_kit::px(40.));
                ws.open_workspace_menu(0, from, at, window, cx);
            })
        });
        draw(&mut cx);
        cx.simulate_keystrokes(keys);
        draw(&mut cx);
        let dialog = dialog(&mut cx);
        workspace.read_with(&cx, |ws, _| {
            let kinds = ws.spaces[0]
                .tabs
                .iter()
                .flat_map(|tab| tab.leaves())
                .filter_map(|pane| Some(ws.panes.get(&pane)?.item.kind))
                .collect();
            (kinds, dialog, ws.overlay.is_some())
        })
    }

    #[gpui_kit::test]
    fn a_local_workspaces_sidebar_menu_keeps_its_order(cx: &mut TestAppContext) {
        use crate::shared::pane::PaneKind::{Agent, Terminal};
        // Rename, Project group…, Badge…, then the new tabs.
        let agent = local_menu(cx, "menu-a", true, 1, "down down down down enter").0;
        assert_eq!(agent, [Agent]);
        let terminal = local_menu(cx, "menu-t", true, 1, "down down down down down enter").0;
        assert_eq!(terminal, [Terminal]);
        // The last one that can be picked: New workspace while Delete is
        // greyed, else Delete.
        let (_, dialog, overlay) = local_menu(cx, "menu-n", true, 1, "up enter");
        assert!(overlay && !dialog);
        let (_, dialog, overlay) = local_menu(cx, "menu-d", true, 2, "up enter");
        assert!(dialog && !overlay);
    }

    #[gpui_kit::test]
    fn a_local_workspaces_chip_menu_has_no_project_group(cx: &mut TestAppContext) {
        use crate::shared::pane::PaneKind::Agent;
        let agent = local_menu(cx, "menu-c", false, 1, "down down down enter").0;
        assert_eq!(agent, [Agent]);
    }

    /// A remembered Leave is about other machines: this computer's detached
    /// session in the selection still ends, as its own × ends it.
    #[gpui_kit::test]
    fn a_remembered_leave_still_ends_this_computers_listed_session(cx: &mut TestAppContext) {
        use std::io::BufRead as _;

        let (workspace, mut cx, saved, _scratch, received) =
            served(cx, "here-leave", two_sessions());
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let here =
            pi_rpc::remote::Connection::plain(pi_rpc::remote::Stream::Unix(ours), "here".into())
                .unwrap();
        let (out, received_here) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(theirs).lines() {
                let Ok(line) = line else { break };
                if let Ok(message) = serde_json::from_str(&line) {
                    let _ = out.send(message);
                }
            }
        });
        cx.update(|_, cx| remote::serve_this_machine(here, vec![listed("mine", None)], cx));
        remember(&mut cx, CloseChoice::Leave);
        draw(&mut cx);
        // This computer's detached rows aren't selectable: both are handed in.
        let mine = remote::SessionRef {
            machine: gentle_core::remote_machines::THIS_MACHINE.into(),
            ..session_at(&saved, "mine")
        };
        let rows = [mine, session_at(&saved, "second")].map(super::super::MachineTarget::Session);
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.close_remote_selection(0, &[], &rows, window, cx);
            })
        });
        draw(&mut cx);
        assert!(closed_ids(&saved, &received, &mut cx).is_empty());
        let (close, _) = sent(&received_here, "close");
        assert_eq!(close["session"], "mine");
    }

    // ── What a close may rely on ─────────────────────────────────────────

    /// Connected again but not listed yet: the sessions held are the old
    /// ones, so what they are doing isn't known.
    fn reconnected(
        cx: &mut VisualTestContext,
        saved: &SavedMachine,
    ) -> std::sync::mpsc::Receiver<serde_json::Value> {
        use std::io::BufRead as _;

        // What the tab sends leaves on the connection's writer thread.
        cx.executor().allow_parking();
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let connection =
            pi_rpc::remote::Connection::plain(pi_rpc::remote::Stream::Unix(ours), "box".into())
                .unwrap();
        let (out, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(theirs).lines() {
                let Ok(line) = line else { break };
                if let Ok(message) = serde_json::from_str(&line) {
                    let _ = out.send(message);
                }
            }
        });
        cx.update(|_, cx| {
            let hello = pi_rpc::remote::plain::hello();
            remote::reconnect(&saved.fingerprint, Some(connection), &hello, cx);
        });
        draw(cx);
        received
    }

    #[gpui_kit::test]
    fn a_row_closed_before_the_new_list_is_asked_about(cx: &mut TestAppContext) {
        let (_workspace, mut cx, saved, _scratch, _old) = served(cx, "relist-row", two_sessions());
        draw(&mut cx);
        let received = reconnected(&mut cx, &saved);
        close_row(&mut cx, "sidebar-close-remote-session-0-0-1");
        assert!(asking(&mut cx));
        assert!(closed_ids(&saved, &received, &mut cx).is_empty());
    }

    #[gpui_kit::test]
    fn a_selection_closed_before_the_new_list_is_asked_about(cx: &mut TestAppContext) {
        let (_workspace, mut cx, saved, _scratch, _old) = served(cx, "relist-sel", two_sessions());
        draw(&mut cx);
        let received = reconnected(&mut cx, &saved);
        close_both(&mut cx);
        assert!(asking(&mut cx));
        assert!(closed_ids(&saved, &received, &mut cx).is_empty());
    }

    /// End, then cancel the local warning: nothing stays armed, so closing
    /// the agent's pane by keyboard asks again.
    #[gpui_kit::test]
    fn an_end_given_up_on_is_asked_again_by_the_keyboard(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, received) = served(cx, "disarmed", two_sessions());
        let _agent = open_played(&workspace, &saved, "second", &mut cx);
        let (agent, id) = workspace.read_with(&cx, |ws, _| {
            (ws.focused_pane().unwrap(), ws.spaces[0].tabs[0].id)
        });
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                let what = (
                    crate::shared::pane::PaneKind::Terminal,
                    std::env::temp_dir(),
                );
                ws.split(
                    crate::shared::pane::SplitAxis::Horizontal,
                    Some(what),
                    false,
                    window,
                    cx,
                );
                let shell = ws.focused_pane().unwrap();
                ws.panes.get_mut(&shell).unwrap().running = true;
                ws.close_tab_by_id(id, window, cx);
            })
        });
        draw(&mut cx);
        assert!(asking(&mut cx));
        let end = center(&mut cx, "remote-close-end");
        cx.simulate_click(end, gpui_kit::Modifiers::none());
        draw(&mut cx);
        assert!(dialog(&mut cx) && !asking(&mut cx), "the local warning");
        cx.simulate_keystrokes("escape");
        draw(&mut cx);
        assert!(!dialog(&mut cx));
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.focus_pane(agent, window, cx);
                ws.on_close_pane(&super::super::super::ClosePane, window, cx);
            })
        });
        draw(&mut cx);
        assert!(asking(&mut cx));
        assert!(closed_ids(&saved, &received, &mut cx).is_empty());
    }

    /// An agent joins a selected tab while the question is up: End was not
    /// said of it, so it is asked again.
    #[gpui_kit::test]
    fn an_agent_the_question_did_not_cover_is_asked_about(cx: &mut TestAppContext) {
        let mut sessions = working_sessions();
        sessions.push(SessionInfo {
            activity: Some(pi_rpc::remote::relay::Activity::Idle),
            ..listed("third", Some("/srv/x"))
        });
        let (workspace, mut cx, saved, _scratch, received) = served(cx, "uncovered", sessions);
        let _first = open_played(&workspace, &saved, "first", &mut cx);
        close_both(&mut cx);
        assert!(asking(&mut cx));
        let first = workspace.read_with(&cx, |ws, _| ws.focused_pane().unwrap());
        let _third = open_played(&workspace, &saved, "third", &mut cx);
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                let joined = ws.spaces[0].tabs[ws.spaces[0].active].id;
                ws.reveal_pane(first, window, cx);
                ws.drop_tab_on_pane(
                    joined,
                    first,
                    super::super::super::DropZone::Right,
                    window,
                    cx,
                );
            })
        });
        draw(&mut cx);
        workspace.read_with(&cx, |ws, _| {
            let tab = ws.spaces[0]
                .tabs
                .iter()
                .find(|t| t.leaves().contains(&first));
            assert_eq!(tab.unwrap().leaves().len(), 2, "the agent joined the tab");
        });
        let end = center(&mut cx, "remote-close-end");
        cx.simulate_click(end, gpui_kit::Modifiers::none());
        draw(&mut cx);
        assert!(asking(&mut cx), "asked again");
        assert!(closed_ids(&saved, &received, &mut cx).is_empty());
    }

    // ── One tab's question covers only the agents it was about ───────────

    /// Open session `id` and move its pane into the tab holding `into`.
    fn join(
        workspace: &Entity<Workspace>,
        saved: &SavedMachine,
        id: &str,
        into: crate::features::workspace::PaneId,
        cx: &mut VisualTestContext,
    ) -> (
        std::sync::mpsc::Receiver<serde_json::Value>,
        std::sync::Arc<pi_rpc::remote::RemoteSession>,
    ) {
        let agent = open_played(workspace, saved, id, cx);
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                let joined = ws.spaces[0].tabs[ws.spaces[0].active].id;
                ws.reveal_pane(into, window, cx);
                let below = super::super::super::DropZone::Bottom;
                ws.drop_tab_on_pane(joined, into, below, window, cx);
            })
        });
        draw(cx);
        agent
    }

    fn close_the_tab(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                let id = ws.spaces[0].tabs[ws.spaces[0].active].id;
                ws.close_tab_by_id(id, window, cx);
            })
        });
        draw(cx);
    }

    fn click_end(cx: &mut VisualTestContext) {
        let end = center(cx, "remote-close-end");
        cx.simulate_click(end, gpui_kit::Modifiers::none());
        draw(cx);
    }

    #[gpui_kit::test]
    fn an_agent_joining_a_tab_before_its_warning_is_accepted_is_asked_about(
        cx: &mut TestAppContext,
    ) {
        let (workspace, mut cx, saved, _scratch, received) =
            served(cx, "tab-uncovered", two_sessions());
        let _first = open_played(&workspace, &saved, "first", &mut cx);
        let first = workspace.read_with(&cx, |ws, _| ws.focused_pane().unwrap());
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                let what = (
                    crate::shared::pane::PaneKind::Terminal,
                    std::env::temp_dir(),
                );
                let axis = crate::shared::pane::SplitAxis::Horizontal;
                ws.split(axis, Some(what), false, window, cx);
                let shell = ws.focused_pane().unwrap();
                ws.panes.get_mut(&shell).unwrap().running = true;
            })
        });
        close_the_tab(&workspace, &mut cx);
        assert!(asking(&mut cx));
        click_end(&mut cx);
        assert!(dialog(&mut cx) && !asking(&mut cx), "the local warning");
        // Another agent joins the tab before the warning is accepted.
        let warning = cx.update(|window, cx| window.focused(cx)).unwrap();
        let _second = join(&workspace, &saved, "second", first, &mut cx);
        workspace.read_with(&cx, |ws, _| {
            let tab = ws.spaces[0]
                .tabs
                .iter()
                .find(|t| t.leaves().contains(&first));
            assert_eq!(tab.unwrap().leaves().len(), 3, "the agent joined the tab");
        });
        cx.update(|window, cx| window.focus(&warning, cx));
        draw(&mut cx);
        cx.simulate_keystrokes("enter");
        draw(&mut cx);
        assert!(asking(&mut cx), "asked again");
        assert!(closed_ids(&saved, &received, &mut cx).is_empty());
    }

    /// The pane holds another agent by the time the question is answered:
    /// End was not said of it.
    #[gpui_kit::test]
    fn a_pane_whose_agent_changed_under_the_question_is_asked_about(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, received) =
            served(cx, "pane-changed", two_sessions());
        let _first = open_played(&workspace, &saved, "first", &mut cx);
        let first = workspace.read_with(&cx, |ws, _| ws.focused_pane().unwrap());
        let _second = open_played(&workspace, &saved, "second", &mut cx);
        let second = workspace.read_with(&cx, |ws, _| ws.focused_pane().unwrap());
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.reveal_pane(first, window, cx);
                ws.close_pane(first, window, cx);
            })
        });
        draw(&mut cx);
        assert!(asking(&mut cx));
        cx.update(|_, cx| {
            workspace.update(cx, |ws, _| {
                let other = ws.panes[&second].session.clone();
                ws.panes.get_mut(&first).unwrap().session = other;
            })
        });
        click_end(&mut cx);
        assert!(asking(&mut cx), "asked again");
        assert!(closed_ids(&saved, &received, &mut cx).is_empty());
    }

    #[gpui_kit::test]
    fn a_tab_with_two_remote_agents_asks_about_both(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, received) = served(cx, "tab-two", two_sessions());
        let _first = open_played(&workspace, &saved, "first", &mut cx);
        let first = workspace.read_with(&cx, |ws, _| ws.focused_pane().unwrap());
        let _second = join(&workspace, &saved, "second", first, &mut cx);
        close_the_tab(&workspace, &mut cx);
        assert!(asking(&mut cx));
        let why = cx.update(|_, cx| {
            crate::shared::language::text(cx, "workspace.remote_close.many.why").replace("{}", "2")
        });
        let shown: &'static str = format!("remote-close-why: {why}").leak();
        assert!(cx.debug_bounds(shown).is_some(), "{shown}");
        click_end(&mut cx);
        assert!(!dialog(&mut cx));
        assert_eq!(closed_ids(&saved, &received, &mut cx), ["first", "second"]);
    }

    #[gpui_kit::test]
    fn a_tab_with_one_remote_agent_takes_one_question(cx: &mut TestAppContext) {
        let (workspace, mut cx, saved, _scratch, received) = served(cx, "tab-one", two_sessions());
        let _first = open_played(&workspace, &saved, "first", &mut cx);
        close_the_tab(&workspace, &mut cx);
        assert!(asking(&mut cx));
        click_end(&mut cx);
        assert!(!dialog(&mut cx));
        assert_eq!(closed_ids(&saved, &received, &mut cx), ["first"]);
    }
}
