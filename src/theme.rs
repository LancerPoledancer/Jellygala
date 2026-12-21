//! Light/dark theme resolution and window-level theme classes.
//!
//! Skins provide the actual palettes; this module only decides which variant
//! is active (including following the desktop's colour-scheme preference).

use gtk4::prelude::*;

use crate::config::ThemeMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedTheme {
    Dark,
    Light,
}

impl ResolvedTheme {
    pub fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }

    pub fn class(self) -> &'static str {
        match self {
            Self::Dark => "jg-theme-dark",
            Self::Light => "jg-theme-light",
        }
    }
}

/// Reads the desktop's `color-scheme` preference, with a GTK fallback for
/// desktops that do not expose the GNOME settings schema.
pub struct SystemTheme {
    settings: Option<gtk4::gio::Settings>,
    fallback_dark: bool,
}

impl SystemTheme {
    pub fn new() -> Self {
        let fallback_dark = gtk4::Settings::default()
            .map(|settings| settings.is_gtk_application_prefer_dark_theme())
            .unwrap_or(false);
        Self {
            settings: interface_settings(),
            fallback_dark,
        }
    }

    pub fn prefers_dark(&self) -> bool {
        let Some(settings) = &self.settings else {
            return self.fallback_dark;
        };
        match settings.string("color-scheme").as_str() {
            "prefer-dark" => true,
            "prefer-light" | "default" => false,
            _ => self.fallback_dark,
        }
    }

    pub fn resolve(&self, mode: ThemeMode) -> ResolvedTheme {
        match mode {
            ThemeMode::Light => ResolvedTheme::Light,
            ThemeMode::Dark => ResolvedTheme::Dark,
            ThemeMode::System => {
                if self.prefers_dark() {
                    ResolvedTheme::Dark
                } else {
                    ResolvedTheme::Light
                }
            }
        }
    }

    /// Watches the desktop preference. Only fires when the schema exists, so
    /// callers can also listen to GTK's `prefer-dark-theme` setting.
    pub fn connect_changed<F>(&self, handler: F)
    where
        F: Fn() + 'static,
    {
        if let Some(settings) = &self.settings {
            settings.connect_changed(Some("color-scheme"), move |_, _| handler());
        }
    }
}

fn interface_settings() -> Option<gtk4::gio::Settings> {
    let source = gtk4::gio::SettingsSchemaSource::default()?;
    let schema = source.lookup("org.gnome.desktop.interface", true)?;
    Some(gtk4::gio::Settings::new_full(
        &schema,
        None::<&gtk4::gio::SettingsBackend>,
        None,
    ))
}

thread_local! {
    /// The scheme last pushed to GTK, to avoid redundant property writes.
    static APPLIED_DARK: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Tells GTK which colour scheme native widgets should use. GTK 4.20 replaces
/// `gtk-application-prefer-dark-theme` with `gtk-interface-color-scheme`
/// (`2` = dark, `3` = light).
fn apply_native_scheme(dark: bool) {
    APPLIED_DARK.with(|slot| {
        if slot.get() == Some(dark) {
            return;
        }
        let Some(settings) = gtk4::Settings::default() else {
            return;
        };
        if settings
            .find_property("gtk-interface-color-scheme")
            .is_some()
        {
            let name = "gtk-interface-color-scheme";
            if let Some(enum_class) = settings
                .property_type(name)
                .and_then(glib::EnumClass::with_type)
            {
                // GtkInterfaceColorScheme: 2 = dark, 3 = light.
                if let Some(value) = enum_class.value(if dark { 2 } else { 3 }) {
                    settings.set_property(name, value.to_value(&enum_class));
                }
            }
        } else if settings.is_gtk_application_prefer_dark_theme() != dark {
            settings.set_gtk_application_prefer_dark_theme(dark);
        }
        slot.set(Some(dark));
    });
}

/// Applies the resolved theme and skin classes to the window. Every descendant
/// inherits the CSS custom properties defined by those classes.
pub fn apply_window_classes(window: &gtk4::ApplicationWindow, theme: ResolvedTheme, skin_id: &str) {
    for class in ["jg-theme-dark", "jg-theme-light"] {
        window.remove_css_class(class);
    }
    window.add_css_class(theme.class());

    let stale: Vec<String> = window
        .css_classes()
        .into_iter()
        .map(|class| class.to_string())
        .filter(|class| class.starts_with("jg-skin-"))
        .collect();
    for class in stale {
        window.remove_css_class(&class);
    }
    window.add_css_class(&format!("jg-skin-{skin_id}"));

    apply_native_scheme(theme.is_dark());
}
