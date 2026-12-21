//! Native menus from the core's menu model (`keybard_overlay_core::menus`).
//!
//! A menu whose entries keep their shape is updated in place (text, check marks, enabled),
//! because replacing a native menu closes it if it is open. Only a change of shape, such as
//! a board arriving, builds a new one.

use keybard_overlay_core::menus::{Entry, same_shape};
use std::collections::HashMap;
use tauri::menu::{
    CheckMenuItem, IsMenuItem, Menu, MenuItem, MenuItemKind, PredefinedMenuItem, Submenu,
};
use tauri::{AppHandle, Wry};

pub type Items = HashMap<String, MenuItemKind<Wry>>;

fn kind(app: &AppHandle, entry: &Entry, items: &mut Items) -> tauri::Result<MenuItemKind<Wry>> {
    let made = match entry {
        Entry::Separator => {
            return Ok(MenuItemKind::Predefined(PredefinedMenuItem::separator(
                app,
            )?));
        }
        Entry::Item { id, label, enabled } => {
            MenuItemKind::MenuItem(MenuItem::with_id(app, id, label, *enabled, None::<&str>)?)
        }
        Entry::Check {
            id,
            label,
            checked,
            enabled,
        } => MenuItemKind::Check(CheckMenuItem::with_id(
            app,
            id,
            label,
            *enabled,
            *checked,
            None::<&str>,
        )?),
        Entry::Submenu {
            id,
            label,
            items: children,
        } => {
            let submenu = Submenu::with_id(app, id, label, true)?;
            for child in children {
                let child = kind(app, child, items)?;
                submenu.append(as_item(&child))?;
            }
            MenuItemKind::Submenu(submenu)
        }
    };
    if let Some(id) = entry.id() {
        items.insert(id.to_string(), made.clone());
    }
    Ok(made)
}

fn as_item(kind: &MenuItemKind<Wry>) -> &dyn IsMenuItem<Wry> {
    match kind {
        MenuItemKind::MenuItem(i) => i,
        MenuItemKind::Submenu(i) => i,
        MenuItemKind::Predefined(i) => i,
        MenuItemKind::Check(i) => i,
        MenuItemKind::Icon(i) => i,
    }
}

/// A new native menu for these entries, and its items by id.
pub fn build(app: &AppHandle, entries: &[Entry]) -> tauri::Result<(Menu<Wry>, Items)> {
    let mut items = Items::new();
    let menu = Menu::new(app)?;
    for entry in entries {
        let made = kind(app, entry, &mut items)?;
        menu.append(as_item(&made))?;
    }
    Ok((menu, items))
}

fn update(old: &[Entry], new: &[Entry], items: &Items, force: bool) {
    for (before, after) in old.iter().zip(new) {
        let Some(item) = after.id().and_then(|id| items.get(id)) else {
            continue;
        };
        match (after, item) {
            (Entry::Item { label, enabled, .. }, MenuItemKind::MenuItem(native))
                if before != after =>
            {
                let _ = native.set_text(label);
                let _ = native.set_enabled(*enabled);
            }
            (
                Entry::Check {
                    label,
                    checked,
                    enabled,
                    ..
                },
                MenuItemKind::Check(native),
            ) => {
                if before != after {
                    let _ = native.set_text(label);
                    let _ = native.set_enabled(*enabled);
                }
                // A native check entry flips itself when clicked: `force` puts every mark
                // back where the settings say, changed or not.
                if force || before != after {
                    let _ = native.set_checked(*checked);
                }
            }
            (
                Entry::Submenu {
                    label,
                    items: children,
                    ..
                },
                MenuItemKind::Submenu(native),
            ) => {
                if let Entry::Submenu {
                    label: old_label,
                    items: old_children,
                    ..
                } = before
                {
                    if old_label != label {
                        let _ = native.set_text(label);
                    }
                    update(old_children, children, items, force);
                }
            }
            _ => {}
        }
    }
}

/// The tray's menu, kept in step with the model.
pub struct Synced {
    entries: Vec<Entry>,
    items: Items,
}

impl Synced {
    pub fn new() -> Synced {
        Synced {
            entries: Vec::new(),
            items: Items::new(),
        }
    }

    /// Brings the native menu to `entries`. Returns a new menu to install when the shape
    /// changed, else None (the existing one was updated in place).
    pub fn sync(&mut self, app: &AppHandle, entries: Vec<Entry>, force: bool) -> Option<Menu<Wry>> {
        if !self.items.is_empty() && same_shape(&self.entries, &entries) {
            if force || self.entries != entries {
                update(&self.entries, &entries, &self.items, force);
                self.entries = entries;
            }
            return None;
        }
        let (menu, items) = build(app, &entries).ok()?;
        self.entries = entries;
        self.items = items;
        Some(menu)
    }
}
