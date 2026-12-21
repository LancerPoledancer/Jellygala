use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gtk4::prelude::*;
use gtk4::{Box as GtkBox, Button, CheckButton, Label, Orientation, Popover};

use crate::config::ThemeMode;
use crate::skin::{SkinManager, SkinState};

/// Header button that opens the settings menu: appearance, account, and any
/// future app settings.
///
/// To add a setting: append a `heading(...)` + widgets block inside
/// [`SettingsMenu::build`], separated from the previous group with `rule()`.
/// Widgets that reflect live state should be plain `CheckButton`s named
/// `skin-<id>` / `theme-<slug>` so `sync_checks` can keep them in sync, or be
/// rebuilt by extending the `rebuild` condition in [`SettingsMenu::refresh`].
pub struct SettingsMenu {
    pub button: Button,
    content: GtkBox,
    manager: Weak<SkinManager>,
    on_logout: Rc<dyn Fn()>,
    built_skins: RefCell<Vec<String>>,
    built_theme: Cell<Option<ThemeMode>>,
    updating: Rc<Cell<bool>>,
}

impl SettingsMenu {
    pub fn new(manager: &Rc<SkinManager>, on_logout: Rc<dyn Fn()>) -> Rc<Self> {
        let button = Button::builder()
            .icon_name("emblem-system-symbolic")
            .tooltip_text("Settings")
            .build();
        button.add_css_class("jg-icon-btn");

        let content = GtkBox::new(Orientation::Vertical, 2);
        let popover = Popover::new();
        popover.add_css_class("jg-menu");
        popover.set_has_arrow(false);
        popover.set_child(Some(&content));
        popover.set_parent(&button);

        {
            let popover = popover.clone();
            button.connect_clicked(move |_| popover.popup());
        }

        Rc::new(Self {
            button,
            content,
            manager: Rc::downgrade(manager),
            on_logout,
            built_skins: RefCell::new(Vec::new()),
            built_theme: Cell::new(None),
            updating: Rc::new(Cell::new(false)),
        })
    }

    pub fn refresh(&self, state: &SkinState) {
        let ids: Vec<String> = state.skins.iter().map(|skin| skin.id.clone()).collect();
        let rebuild =
            *self.built_skins.borrow() != ids || self.built_theme.get() != Some(state.mode);
        if rebuild {
            self.build(state);
        } else {
            self.sync_checks(state);
        }
    }

    fn sync_checks(&self, state: &SkinState) {
        self.updating.set(true);
        let mut child = self.content.first_child();
        while let Some(widget) = child {
            let next = widget.next_sibling();
            if let Some(check) = widget.downcast_ref::<CheckButton>() {
                let name = check.widget_name();
                if let Some(id) = name.strip_prefix("skin-") {
                    if !id.is_empty() {
                        check.set_active(id == state.skin.id);
                    }
                } else if let Some(mode) = name.strip_prefix("theme-") {
                    let mode = match mode {
                        "light" => Some(ThemeMode::Light),
                        "dark" => Some(ThemeMode::Dark),
                        "system" => Some(ThemeMode::System),
                        _ => None,
                    };
                    if let Some(mode) = mode {
                        check.set_active(mode == state.mode);
                    }
                }
            }
            child = next;
        }
        self.updating.set(false);
    }

    fn build(&self, state: &SkinState) {
        self.updating.set(true);
        while let Some(child) = self.content.first_child() {
            self.content.remove(&child);
        }

        // ----- Appearance -----

        self.content.append(&heading("Skin"));
        let mut group: Option<CheckButton> = None;
        for skin in &state.skins {
            let check = CheckButton::with_label(&skin.name);
            check.add_css_class("jg-menu-check");
            check.set_widget_name(&format!("skin-{}", skin.id));
            let tooltip = if !skin.description.is_empty() {
                skin.description.clone()
            } else if !skin.author.is_empty() {
                format!("By {}", skin.author)
            } else if skin.builtin {
                "Built-in skin".to_string()
            } else {
                "User skin".to_string()
            };
            check.set_tooltip_text(Some(&tooltip));
            if let Some(first) = &group {
                check.set_group(Some(first));
            } else {
                group = Some(check.clone());
            }
            check.set_active(skin.id == state.skin.id);
            let manager = self.manager.clone();
            let id = skin.id.clone();
            let updating = self.updating.clone();
            check.connect_toggled(move |check| {
                if updating.get() || !check.is_active() {
                    return;
                }
                if let Some(manager) = manager.upgrade() {
                    manager.set_skin(&id);
                }
            });
            self.content.append(&check);
        }

        self.content.append(&rule());
        self.content.append(&heading("Theme"));

        let mut group: Option<CheckButton> = None;
        for mode in [ThemeMode::Light, ThemeMode::Dark, ThemeMode::System] {
            let check = CheckButton::with_label(mode.label());
            check.add_css_class("jg-menu-check");
            let slug = match mode {
                ThemeMode::Light => "light",
                ThemeMode::Dark => "dark",
                ThemeMode::System => "system",
            };
            check.set_widget_name(&format!("theme-{slug}"));
            if let Some(first) = &group {
                check.set_group(Some(first));
            } else {
                group = Some(check.clone());
            }
            check.set_active(mode == state.mode);
            let manager = self.manager.clone();
            let updating = self.updating.clone();
            check.connect_toggled(move |check| {
                if updating.get() || !check.is_active() {
                    return;
                }
                if let Some(manager) = manager.upgrade() {
                    manager.set_theme(mode);
                }
            });
            self.content.append(&check);
        }

        self.content.append(&rule());

        let reload = Button::with_label("Reload skin");
        reload.add_css_class("jg-menu-item");
        {
            let manager = self.manager.clone();
            reload.connect_clicked(move |_| {
                if let Some(manager) = manager.upgrade() {
                    manager.reload();
                }
            });
        }
        self.content.append(&reload);

        let folder = Button::with_label("Open skins folder");
        folder.add_css_class("jg-menu-item");
        {
            let manager = self.manager.clone();
            folder.connect_clicked(move |_| {
                if let Some(manager) = manager.upgrade() {
                    manager.open_skins_folder();
                }
            });
        }
        self.content.append(&folder);

        // ----- Account -----

        self.content.append(&rule());
        self.content.append(&heading("Account"));

        let logout = Button::with_label("Log out");
        logout.add_css_class("jg-menu-item");
        {
            let on_logout = self.on_logout.clone();
            logout.connect_clicked(move |_| on_logout());
        }
        self.content.append(&logout);

        *self.built_skins.borrow_mut() = state.skins.iter().map(|skin| skin.id.clone()).collect();
        self.built_theme.set(Some(state.mode));
        self.updating.set(false);
    }
}

fn heading(text: &str) -> Label {
    let label = Label::builder().label(text).xalign(0.0).build();
    label.add_css_class("jg-menu-heading");
    label
}

fn rule() -> GtkBox {
    let rule = GtkBox::new(Orientation::Horizontal, 0);
    rule.add_css_class("jg-rule");
    rule.set_size_request(-1, 1);
    rule.set_margin_top(4);
    rule.set_margin_bottom(4);
    rule
}
