//! A tab row's right-click menu as it is drawn: lines, order, separators,
//! greyed items, and what picking one does.

use super::tab_order::Choice;
use super::tab_panel::TabMenu;
use super::view::tests::workspace_window;
use super::{Tab, TabState, Workspace};
use crate::features::workspaces::{SavedPane, SavedTab};
use crate::shared::pane::{PaneKind, PaneTree};
use gentle_core::workspaces::TabOrder;
use gpui_kit::{Context, Entity, TestAppContext, VisualTestContext, Window, point, px};

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
}

fn open(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    menu: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
) {
    cx.update(|window, cx| ws.update(cx, |ws, cx| menu(ws, window, cx)));
    draw(cx);
}

/// The open menu's lines: `-` a separator, `(label)` a greyed item.
fn lines(cx: &mut VisualTestContext) -> Vec<String> {
    cx.simulate_accessibility_activation();
    cx.update(|window, _| window.refresh());
    draw(cx);
    let tree = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .unwrap();
    let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
    let mut items: Vec<(usize, String)> = tree["nodes"]
        .as_object()
        .unwrap()
        .values()
        .filter(|node| node["aria"]["role"] == "MenuItem")
        .map(|node| {
            let id = node["element_id"].as_str().unwrap();
            let at = id.trim_start_matches("Integer(").trim_end_matches(')');
            let label = node["aria"]["label"].as_str().unwrap();
            let clicks = node["aria"]["on_action"]
                .as_array()
                .is_some_and(|actions| actions.iter().any(|action| action == "Click"));
            let line = if clicks {
                label.to_owned()
            } else {
                format!("({label})")
            };
            (at.parse().unwrap(), line)
        })
        .collect();
    items.sort();
    let mut lines = Vec::new();
    let mut next = 0;
    for (at, line) in items {
        if at > next {
            lines.push("-".to_owned());
        }
        next = at + 1;
        lines.push(line);
    }
    lines
}

fn tab_menu() -> TabMenu {
    TabMenu {
        space: 0,
        id: 1,
        can_rename: true,
        pinned: false,
        can_up: false,
        can_down: true,
        compact: false,
        on_server: false,
    }
}

fn shows_tab(ws: &Entity<Workspace>, cx: &mut VisualTestContext, tab: TabMenu, expected: &[&str]) {
    open(ws, cx, |ws, window, cx| {
        ws.open_tab_menu(tab, point(px(20.), px(20.)), window, cx)
    });
    assert_eq!(lines(cx), expected);
}

#[::gpui::test]
fn a_tab_rows_menu(cx: &mut TestAppContext) {
    let (ws, mut cx) = workspace_window(cx);
    let cx = &mut cx;
    // An agent first in its list.
    shows_tab(
        &ws,
        cx,
        tab_menu(),
        &[
            "Pin tab",
            "Rename",
            "-",
            "(Move up)",
            "Move down",
            "-",
            "Close tab",
        ],
    );
    // Not an agent, last in its list, pinned.
    let last = TabMenu {
        can_rename: false,
        pinned: true,
        can_up: true,
        can_down: false,
        ..tab_menu()
    };
    shows_tab(
        &ws,
        cx,
        last,
        &[
            "Unpin tab",
            "(Rename)",
            "-",
            "Move up",
            "(Move down)",
            "-",
            "Close tab",
        ],
    );
    let horizontal = TabMenu {
        compact: true,
        ..tab_menu()
    };
    shows_tab(
        &ws,
        cx,
        horizontal,
        &["Pin tab", "Rename", "-", "Close tab"],
    );
    let on_server = TabMenu {
        on_server: true,
        ..tab_menu()
    };
    shows_tab(
        &ws,
        cx,
        on_server,
        &[
            "Pin tab",
            "Rename",
            "-",
            "(Move up)",
            "Move down",
            "-",
            "Leave running in background",
            "Close tab",
        ],
    );
}

fn unbuilt(id: usize) -> Tab {
    Tab {
        id,
        pinned: false,
        state: TabState::Unbuilt(SavedTab {
            stamps: Default::default(),
            layout: PaneTree::Leaf(SavedPane {
                agent: None,
                kind: PaneKind::Terminal,
                cwd: std::env::temp_dir(),
                path: None,
                title: None,
                session: None,
                served: None,
            }),
            focused: 0,
            pinned: false,
        }),
    }
}

#[::gpui::test]
fn a_tab_rows_items_pin_move_and_close(cx: &mut TestAppContext) {
    let (ws, mut cx) = workspace_window(cx);
    let cx = &mut cx;
    // Drawn in the order they are saved.
    cx.update(|_, cx| cx.set_global(Choice(TabOrder::Manual)));
    // In a workspace not shown, closing builds no neighbour.
    ws.update(cx, |ws, _| {
        ws.spaces[1].tabs = vec![unbuilt(1), unbuilt(2), unbuilt(3)]
    });
    let mut pick = |id: usize, keys: &str| -> Vec<(usize, bool)> {
        let tab = TabMenu {
            space: 1,
            id,
            can_up: true,
            ..tab_menu()
        };
        open(&ws, cx, |ws, window, cx| {
            ws.open_tab_menu(tab, point(px(20.), px(20.)), window, cx)
        });
        cx.simulate_keystrokes(keys);
        draw(cx);
        ws.read_with(cx, |ws, _| {
            ws.spaces[1].tabs.iter().map(|t| (t.id, t.pinned)).collect()
        })
    };
    // Pin, then Move up and Move down, then Close (the last line).
    assert_eq!(pick(3, "down enter"), [(3, true), (1, false), (2, false)]);
    assert_eq!(
        pick(2, "down down down enter")[1..],
        [(2, false), (1, false)]
    );
    assert_eq!(
        pick(2, "down down down down enter")[1..],
        [(1, false), (2, false)]
    );
    assert_eq!(pick(1, "up enter"), [(3, true), (2, false)]);
}
