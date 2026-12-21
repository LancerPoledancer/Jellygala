//! Skin discovery, validation, and live activation.
//!
//! A skin is a folder with a `skin.toml` manifest, a `style.css` stylesheet,
//! and optional fonts and images. Built-in skins are embedded in the binary and
//! staged into a cache directory; user skins are read straight from
//! `~/.config/jellygala/skins/<id>/`.
//!
//! Stylesheets are layered:
//!   1. `base.css` (structure and neutral fallbacks, always on)
//!   2. the active skin's `style.css`
//!   3. `~/.config/jellygala/custom.css` (user overrides, optional)
//!
//! Every layer is parsed into a separate provider before it is attached, so a
//! broken edit never takes down the running UI.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use gtk4::prelude::*;
use serde::Deserialize;

use crate::config::{self, Settings, ThemeMode};
use crate::theme::{self, ResolvedTheme, SystemTheme};

pub const FALLBACK_SKIN: &str = "deco";

const SKIN_PROVIDER_PRIORITY: u32 = gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION + 1;
const CUSTOM_PROVIDER_PRIORITY: u32 = gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION + 2;

// ---------- Manifest ----------

#[derive(Debug, Clone, Deserialize, Default)]
struct SkinManifest {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    fonts: Vec<String>,
    #[serde(default)]
    background: BackgroundManifest,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct BackgroundManifest {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    dark: ColorManifest,
    #[serde(default)]
    light: ColorManifest,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct ColorManifest {
    base: Option<String>,
    line: Option<String>,
    glow: Option<String>,
    ring: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackgroundKind {
    #[default]
    None,
    Sunburst,
    Liquid,
}

impl BackgroundKind {
    fn parse(kind: &str) -> Result<Self> {
        match kind.trim() {
            "" | "none" => Ok(Self::None),
            "sunburst" => Ok(Self::Sunburst),
            "liquid" => Ok(Self::Liquid),
            other => bail!("unknown background kind `{other}` (use sunburst, liquid, or none)"),
        }
    }
}

/// A colour from a skin manifest.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgb {
    pub r: f64,
    pub g: f64,
    pub b: f64,
}

impl Rgb {
    pub fn from_hex(value: &str) -> Option<Self> {
        let value = value.trim().trim_start_matches('#');
        if value.len() != 6 {
            return None;
        }
        let channel = |index: usize| {
            u8::from_str_radix(&value[index..index + 2], 16)
                .ok()
                .map(|byte| f64::from(byte) / 255.0)
        };
        Some(Self {
            r: channel(0)?,
            g: channel(2)?,
            b: channel(4)?,
        })
    }

    fn parse(value: &Option<String>, field: &str) -> Result<Option<Self>> {
        match value {
            None => Ok(None),
            Some(text) => Rgb::from_hex(text)
                .map(Some)
                .ok_or_else(|| anyhow!("background.{field} is not a #rrggbb colour: `{text}`")),
        }
    }
}

/// Palette handed to the Cairo background renderer.
#[derive(Debug, Clone, Copy)]
pub struct BackgroundStyle {
    pub kind: BackgroundKind,
    pub base: Rgb,
    pub line: Rgb,
    pub glow: Rgb,
    pub ring: Rgb,
    /// True in the dark variant; used for vignette tinting.
    pub dark: bool,
}

#[derive(Debug, Clone)]
struct BackgroundSpec {
    kind: BackgroundKind,
    dark: BackgroundColors,
    light: BackgroundColors,
}

#[derive(Debug, Clone, Copy, Default)]
struct BackgroundColors {
    base: Option<Rgb>,
    line: Option<Rgb>,
    glow: Option<Rgb>,
    ring: Option<Rgb>,
}

impl BackgroundSpec {
    fn for_theme(&self, theme: ResolvedTheme) -> BackgroundStyle {
        let colors = match theme {
            ResolvedTheme::Dark => self.dark,
            ResolvedTheme::Light => self.light,
        };
        let fallbacks = match theme {
            ResolvedTheme::Dark => BackgroundStyle {
                kind: self.kind,
                dark: theme.is_dark(),
                base: Rgb {
                    r: 0.039,
                    g: 0.059,
                    b: 0.071,
                },
                line: Rgb {
                    r: 0.788,
                    g: 0.643,
                    b: 0.361,
                },
                glow: Rgb {
                    r: 0.851,
                    g: 0.541,
                    b: 0.310,
                },
                ring: Rgb {
                    r: 0.208,
                    g: 0.345,
                    b: 0.353,
                },
            },
            ResolvedTheme::Light => BackgroundStyle {
                kind: self.kind,
                dark: theme.is_dark(),
                base: Rgb {
                    r: 0.910,
                    g: 0.875,
                    b: 0.788,
                },
                line: Rgb {
                    r: 0.643,
                    g: 0.569,
                    b: 0.416,
                },
                glow: Rgb {
                    r: 0.788,
                    g: 0.643,
                    b: 0.361,
                },
                ring: Rgb {
                    r: 0.765,
                    g: 0.706,
                    b: 0.569,
                },
            },
        };
        BackgroundStyle {
            kind: self.kind,
            dark: theme.is_dark(),
            base: colors.base.unwrap_or(fallbacks.base),
            line: colors.line.unwrap_or(fallbacks.line),
            glow: colors.glow.unwrap_or(fallbacks.glow),
            ring: colors.ring.unwrap_or(fallbacks.ring),
        }
    }
}

// ---------- Skin ----------

#[derive(Debug, Clone)]
pub struct Skin {
    pub id: String,
    pub name: String,
    pub description: String,
    pub author: String,
    pub builtin: bool,
    pub dir: PathBuf,
    fonts: Vec<PathBuf>,
    background: BackgroundSpec,
}

impl Skin {
    /// Loads and validates a skin directory.
    pub fn load(dir: &Path, builtin: bool) -> Result<Self> {
        let manifest_path = dir.join("skin.toml");
        let text = fs::read_to_string(&manifest_path)
            .with_context(|| format!("reading {}", manifest_path.display()))?;
        let manifest: SkinManifest = toml::from_str(&text)
            .with_context(|| format!("parsing {}", manifest_path.display()))?;

        let id = if manifest.id.trim().is_empty() {
            dir.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_string()
        } else {
            manifest.id.trim().to_string()
        };
        if id.is_empty()
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            bail!("skin id `{id}` may only contain letters, digits, `-`, and `_`");
        }

        let style_path = dir.join("style.css");
        if !style_path.is_file() {
            bail!("missing {}", style_path.display());
        }

        let mut fonts = Vec::new();
        for font in &manifest.fonts {
            let relative = Path::new(font);
            if relative.is_absolute() || font.split(['/', '\\']).any(|part| part == "..") {
                bail!("font path `{font}` must stay inside the skin folder");
            }
            let path = dir.join(relative);
            if !path.is_file() {
                bail!("missing font {}", path.display());
            }
            fonts.push(path);
        }

        let kind = BackgroundKind::parse(&manifest.background.kind)
            .with_context(|| format!("skin `{id}`"))?;
        let dark = BackgroundColors {
            base: Rgb::parse(&manifest.background.dark.base, "dark.base")?,
            line: Rgb::parse(&manifest.background.dark.line, "dark.line")?,
            glow: Rgb::parse(&manifest.background.dark.glow, "dark.glow")?,
            ring: Rgb::parse(&manifest.background.dark.ring, "dark.ring")?,
        };
        let light = BackgroundColors {
            base: Rgb::parse(&manifest.background.light.base, "light.base")?,
            line: Rgb::parse(&manifest.background.light.line, "light.line")?,
            glow: Rgb::parse(&manifest.background.light.glow, "light.glow")?,
            ring: Rgb::parse(&manifest.background.light.ring, "light.ring")?,
        };

        Ok(Self {
            id: id.clone(),
            name: if manifest.name.trim().is_empty() {
                id
            } else {
                manifest.name.trim().to_string()
            },
            description: manifest.description.trim().to_string(),
            author: manifest.author.trim().to_string(),
            builtin,
            dir: dir.to_path_buf(),
            fonts,
            background: BackgroundSpec { kind, dark, light },
        })
    }

    pub fn style_path(&self) -> PathBuf {
        self.dir.join("style.css")
    }

    pub fn fonts(&self) -> &[PathBuf] {
        &self.fonts
    }

    pub fn background(&self, theme: ResolvedTheme) -> BackgroundStyle {
        self.background.for_theme(theme)
    }
}

/// Summary used to populate the appearance menu.
#[derive(Debug, Clone)]
pub struct SkinSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    pub author: String,
    pub builtin: bool,
}

#[derive(Debug, Clone)]
pub struct SkinState {
    pub skin: Skin,
    pub mode: ThemeMode,
    pub theme: ResolvedTheme,
    pub background: BackgroundStyle,
    pub skins: Vec<SkinSummary>,
}

/// Discovers built-in skins from the staged asset directory and user skins from
/// `~/.config/jellygala/skins`. Invalid skins are skipped with a warning.
pub fn discover_skins(builtin_root: &Path, user_root: &Path) -> Vec<Skin> {
    let mut skins = Vec::new();
    for id in crate::assets::builtin_ids() {
        let dir = builtin_root.join("skins").join(id);
        match Skin::load(&dir, true) {
            Ok(skin) => skins.push(skin),
            Err(err) => eprintln!("warning: built-in skin `{id}` is invalid: {err:#}"),
        }
    }

    let mut user_skins = Vec::new();
    if let Ok(entries) = fs::read_dir(user_root) {
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() || !dir.join("skin.toml").is_file() {
                continue;
            }
            match Skin::load(&dir, false) {
                Ok(skin) => {
                    if skins.iter().any(|existing| existing.id == skin.id) {
                        eprintln!(
                            "warning: ignoring user skin `{}` (id `{}` is already taken)",
                            dir.display(),
                            skin.id
                        );
                    } else {
                        user_skins.push(skin);
                    }
                }
                Err(err) => {
                    eprintln!("warning: ignoring user skin at {}: {err:#}", dir.display())
                }
            }
        }
    }
    user_skins.sort_by_key(|skin| skin.name.to_lowercase());
    skins.extend(user_skins);
    skins
}

fn summarize(skins: &[Skin]) -> Vec<SkinSummary> {
    skins
        .iter()
        .map(|skin| SkinSummary {
            id: skin.id.clone(),
            name: skin.name.clone(),
            description: skin.description.clone(),
            author: skin.author.clone(),
            builtin: skin.builtin,
        })
        .collect()
}

// ---------- Manager ----------

struct State {
    active: Skin,
    theme: ResolvedTheme,
    skins: Vec<Skin>,
    skin_provider: Option<gtk4::CssProvider>,
    custom_provider: Option<gtk4::CssProvider>,
}

type SkinListener = Rc<dyn Fn(&SkinState)>;
type NoticeHandler = Rc<dyn Fn(Option<&str>)>;

pub struct SkinManager {
    window: gtk4::ApplicationWindow,
    display: gtk4::gdk::Display,
    builtin_root: PathBuf,
    user_root: PathBuf,
    state: RefCell<State>,
    settings: RefCell<Settings>,
    system: SystemTheme,
    monitors: RefCell<Vec<gtk4::gio::FileMonitor>>,
    pending_reload: RefCell<Option<glib::SourceId>>,
    listeners: RefCell<Vec<SkinListener>>,
    on_notice: RefCell<Option<NoticeHandler>>,
}

impl SkinManager {
    pub fn new(window: &gtk4::ApplicationWindow, builtin_root: PathBuf) -> Result<Rc<Self>> {
        let config_dir = config::config_dir();
        fs::create_dir_all(&config_dir)
            .with_context(|| format!("creating {}", config_dir.display()))?;
        let user_root = config::skins_dir();
        fs::create_dir_all(&user_root)
            .with_context(|| format!("creating {}", user_root.display()))?;

        let settings = config::load_settings();
        let skins = discover_skins(&builtin_root, &user_root);
        let active = skins
            .iter()
            .find(|skin| skin.id == settings.skin)
            .or_else(|| skins.iter().find(|skin| skin.id == FALLBACK_SKIN))
            .or_else(|| skins.first())
            .cloned()
            .ok_or_else(|| anyhow!("no usable skins were found"))?;

        let base_provider = gtk4::CssProvider::new();
        let base_path = crate::assets::base_css_path(&builtin_root);
        base_provider.load_from_path(&base_path);
        gtk4::style_context_add_provider_for_display(
            &WidgetExt::display(window),
            &base_provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );

        let system = SystemTheme::new();
        let theme = system.resolve(settings.theme);

        let manager = Rc::new(Self {
            window: window.clone(),
            display: WidgetExt::display(window),
            builtin_root,
            user_root,
            state: RefCell::new(State {
                active,
                theme,
                skins,
                skin_provider: None,
                custom_provider: None,
            }),
            settings: RefCell::new(settings),
            system,
            monitors: RefCell::new(Vec::new()),
            pending_reload: RefCell::new(None),
            listeners: RefCell::new(Vec::new()),
            on_notice: RefCell::new(None),
        });

        manager.install_theme_watch();
        manager.activate_initial();
        Ok(manager)
    }

    /// Adds a listener that is called whenever the skin or theme changes. The
    /// manager keeps the listener alive for as long as it lives.
    pub fn add_listener<F>(&self, listener: F)
    where
        F: Fn(&SkinState) + 'static,
    {
        self.listeners.borrow_mut().push(Rc::new(listener));
    }

    pub fn set_on_notice<F>(&self, handler: F)
    where
        F: Fn(Option<&str>) + 'static,
    {
        *self.on_notice.borrow_mut() = Some(Rc::new(handler));
    }

    pub fn state(&self) -> SkinState {
        let state = self.state.borrow();
        SkinState {
            skin: state.active.clone(),
            mode: self.settings.borrow().theme,
            theme: state.theme,
            background: state.active.background(state.theme),
            skins: summarize(&state.skins),
        }
    }

    pub fn active_id(&self) -> String {
        self.state.borrow().active.id.clone()
    }

    pub fn set_skin(self: &Rc<Self>, id: &str) {
        let target = self
            .state
            .borrow()
            .skins
            .iter()
            .find(|skin| skin.id == id)
            .cloned();
        let Some(target) = target else {
            self.notify(Some(&format!("There is no skin named `{id}`.")));
            return;
        };
        if target.id == self.active_id() && self.state.borrow().skin_provider.is_some() {
            return;
        }
        if !self.activate(target, true) {
            self.fallback();
        }
    }

    pub fn set_theme(&self, mode: ThemeMode) {
        {
            let mut settings = self.settings.borrow_mut();
            if settings.theme == mode {
                return;
            }
            settings.theme = mode;
        }
        self.remember(|settings| settings.theme = mode);
        self.refresh_theme();
        self.emit();
    }

    /// Persists the in-memory settings after merging them with the file on
    /// disk, so a writer cannot clobber fields owned elsewhere (e.g. the
    /// startup-cached copy reverting a volume change). The in-memory copy is
    /// then re-synced with the stored contents.
    fn remember(&self, apply: impl FnOnce(&mut Settings)) {
        match config::update_settings(apply) {
            Ok(stored) => *self.settings.borrow_mut() = stored,
            Err(err) => eprintln!("warning: could not save settings: {err:#}"),
        }
    }

    /// Re-reads the active skin, its manifest, and `custom.css` from disk.
    pub fn reload(self: &Rc<Self>) {
        // Any file event during our own writes is not interesting.
        if let Some(source) = self.pending_reload.borrow_mut().take() {
            source.remove();
        }

        let skins = discover_skins(&self.builtin_root, &self.user_root);
        let active_id = self.active_id();
        let target = skins
            .iter()
            .find(|skin| skin.id == active_id)
            .cloned()
            .or_else(|| skins.iter().find(|skin| skin.id == FALLBACK_SKIN).cloned())
            .or_else(|| skins.first().cloned());
        let Some(target) = target else {
            self.notify(Some("No skins are available. Restore the built-in skins."));
            return;
        };

        self.state.borrow_mut().skins = skins;
        let ok = self.activate(target, false);
        self.reload_custom_css();
        if !ok {
            self.fallback();
        }
        self.emit();
    }

    pub fn open_skins_folder(&self) {
        if let Err(err) = fs::create_dir_all(&self.user_root) {
            self.notify(Some(&format!(
                "Could not create {}: {err}",
                self.user_root.display()
            )));
            return;
        }
        let uri = gtk4::gio::File::for_path(&self.user_root).uri();
        if let Err(err) =
            gtk4::gio::AppInfo::launch_default_for_uri(&uri, None::<&gtk4::gio::AppLaunchContext>)
        {
            self.notify(Some(&format!("Could not open the skins folder: {err}")));
        }
    }

    // ----- internals -----

    fn activate_initial(self: &Rc<Self>) {
        let active = self.state.borrow().active.clone();
        if !self.activate(active, false) {
            self.fallback();
        }
        self.reload_custom_css();
        self.watch_files();
        self.emit();
    }

    fn install_theme_watch(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.system.connect_changed(move || {
            if let Some(manager) = weak.upgrade() {
                if manager.settings.borrow().theme == ThemeMode::System {
                    manager.refresh_theme();
                    manager.emit();
                }
            }
        });

        let weak = Rc::downgrade(self);
        if let Some(gtk_settings) = gtk4::Settings::default() {
            gtk_settings.connect_notify_local(
                Some("gtk-application-prefer-dark-theme"),
                move |_, _| {
                    if let Some(manager) = weak.upgrade() {
                        if manager.settings.borrow().theme == ThemeMode::System {
                            manager.refresh_theme();
                            manager.emit();
                        }
                    }
                },
            );
        }
    }

    fn refresh_theme(&self) {
        let mode = self.settings.borrow().theme;
        let resolved = self.system.resolve(mode);
        let id = self.state.borrow().active.id.clone();
        self.state.borrow_mut().theme = resolved;
        theme::apply_window_classes(&self.window, resolved, &id);
    }

    /// Loads, validates, and applies a skin. Returns false when it was rejected.
    fn activate(self: &Rc<Self>, candidate: Skin, persist: bool) -> bool {
        let skin = match Skin::load(&candidate.dir, candidate.builtin) {
            Ok(skin) => skin,
            Err(err) => {
                self.notify(Some(&format!(
                    "Could not load skin `{}`: {err:#}",
                    candidate.id
                )));
                return false;
            }
        };

        if let Some(problem) = validate_stylesheet(&skin) {
            self.notify(Some(&format!(
                "Skin `{}` was not applied: {problem}",
                skin.name
            )));
            return false;
        }

        // Fonts first so the stylesheet can reference their families.
        if let Some(font_map) = self.window.pango_context().font_map() {
            for font in skin.fonts() {
                if let Err(err) = font_map.add_font_file(font) {
                    eprintln!("warning: could not load font {}: {err}", font.display());
                }
            }
        } else {
            eprintln!("warning: no Pango font map; bundled fonts are unavailable");
        }

        let provider = gtk4::CssProvider::new();
        provider.load_from_path(skin.style_path());

        let display = self.display.clone();
        {
            let mut state = self.state.borrow_mut();
            if let Some(old) = state.skin_provider.take() {
                gtk4::style_context_remove_provider_for_display(&display, &old);
            }
            gtk4::style_context_add_provider_for_display(
                &display,
                &provider,
                SKIN_PROVIDER_PRIORITY,
            );
            state.skin_provider = Some(provider);
            state.active = skin;
        }

        let resolved = self.system.resolve(self.settings.borrow().theme);
        let id = self.state.borrow().active.id.clone();
        self.state.borrow_mut().theme = resolved;
        theme::apply_window_classes(&self.window, resolved, &id);

        if persist {
            self.remember(|settings| settings.skin = id);
        }

        self.notify(None);
        self.watch_files();
        self.emit();
        true
    }

    fn fallback(self: &Rc<Self>) {
        let fallback = self
            .state
            .borrow()
            .skins
            .iter()
            .find(|skin| skin.id == FALLBACK_SKIN)
            .cloned();
        if let Some(skin) = fallback {
            if self.active_id() != skin.id {
                self.activate(skin, true);
            }
        }
    }

    fn reload_custom_css(self: &Rc<Self>) {
        let path = config::custom_css_path();
        if !path.is_file() {
            let mut state = self.state.borrow_mut();
            if let Some(old) = state.custom_provider.take() {
                gtk4::style_context_remove_provider_for_display(&self.display, &old);
            }
            return;
        }

        let errors = Rc::new(RefCell::new(Vec::new()));
        let provider = gtk4::CssProvider::new();
        {
            let errors = errors.clone();
            provider.connect_parsing_error(move |_, section, error| {
                errors.borrow_mut().push(format_error(section, error));
            });
        }
        provider.load_from_path(&path);
        let errors = errors.borrow();
        if !errors.is_empty() {
            self.notify(Some(&format!(
                "custom.css was not applied: {}",
                errors.join("; ")
            )));
            return;
        }
        drop(errors);

        let mut state = self.state.borrow_mut();
        if let Some(old) = state.custom_provider.take() {
            gtk4::style_context_remove_provider_for_display(&self.display, &old);
        }
        gtk4::style_context_add_provider_for_display(
            &self.display,
            &provider,
            CUSTOM_PROVIDER_PRIORITY,
        );
        state.custom_provider = Some(provider);
    }

    fn watch_files(self: &Rc<Self>) {
        let mut watches = Vec::new();
        {
            let state = self.state.borrow();
            watches.push(state.active.style_path());
            watches.push(state.active.dir.join("skin.toml"));
        }
        watches.push(config::custom_css_path());

        self.monitors.borrow_mut().clear();
        for path in watches {
            let file = gtk4::gio::File::for_path(&path);
            let monitor = match file.monitor_file(
                gtk4::gio::FileMonitorFlags::NONE,
                None::<&gtk4::gio::Cancellable>,
            ) {
                Ok(monitor) => monitor,
                Err(err) => {
                    eprintln!("warning: cannot watch {}: {err}", path.display());
                    continue;
                }
            };
            let weak = Rc::downgrade(self);
            monitor.connect_changed(move |_, _, _, _| {
                if let Some(manager) = weak.upgrade() {
                    manager.schedule_reload();
                }
            });
            self.monitors.borrow_mut().push(monitor);
        }
    }

    fn schedule_reload(self: &Rc<Self>) {
        if let Some(source) = self.pending_reload.borrow_mut().take() {
            source.remove();
        }
        let weak = Rc::downgrade(self);
        let source = glib::timeout_add_local_once(Duration::from_millis(250), move || {
            if let Some(manager) = weak.upgrade() {
                // The one-shot source has already fired and cannot be removed
                // again; clear it before `reload` takes the slot.
                manager.pending_reload.borrow_mut().take();
                manager.reload();
            }
        });
        *self.pending_reload.borrow_mut() = Some(source);
    }

    fn notify(&self, message: Option<&str>) {
        let handler = self.on_notice.borrow().clone();
        if let Some(handler) = handler {
            handler(message);
        }
        if let Some(message) = message {
            eprintln!("skin: {message}");
        }
    }

    fn emit(&self) {
        let state = self.state();
        let listeners = self.listeners.borrow().clone();
        for listener in listeners {
            listener(&state);
        }
    }
}

fn format_error(section: &gtk4::CssSection, error: &glib::Error) -> String {
    let location = section.start_location();
    let location = format!("{}:{}: ", location.lines() + 1, location.line_chars() + 1);
    format!("{location}{error}")
}

/// Parses the stylesheet in isolation and checks that relative `url()` assets
/// exist, so a broken skin can be rejected before it is attached.
fn validate_stylesheet(skin: &Skin) -> Option<String> {
    let path = skin.style_path();
    let css = match fs::read_to_string(&path) {
        Ok(css) => css,
        Err(err) => return Some(format!("{}: {err}", path.display())),
    };

    let errors = Rc::new(RefCell::new(Vec::new()));
    let provider = gtk4::CssProvider::new();
    {
        let errors = errors.clone();
        provider.connect_parsing_error(move |_, section, error| {
            errors.borrow_mut().push(format_error(section, error));
        });
    }
    provider.load_from_data(&css);
    let errors = errors.borrow();
    if !errors.is_empty() {
        return Some(errors.join("; "));
    }
    drop(errors);

    let missing = missing_url_assets(&css, &skin.dir);
    if !missing.is_empty() {
        return Some(format!("missing image or font {}", missing.join(", ")));
    }
    None
}

/// Finds relative `url()` references that do not resolve inside the skin.
fn missing_url_assets(css: &str, dir: &Path) -> Vec<String> {
    let mut missing = Vec::new();
    let mut rest = css;
    while let Some(start) = rest.find("url(") {
        let after = &rest[start + 4..];
        let end = match after.find(')') {
            Some(end) => end,
            None => break,
        };
        let raw = after[..end].trim().trim_matches(['"', '\'']).trim();
        if !raw.is_empty()
            && !raw.starts_with("data:")
            && !raw.starts_with("http:")
            && !raw.starts_with("https:")
            && !raw.starts_with("file:")
            && !raw.starts_with("resource:")
            && !Path::new(raw).is_absolute()
            && !dir.join(raw).exists()
        {
            missing.push(format!("`{raw}`"));
        }
        rest = &after[end + 1..];
    }
    missing
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("jellygala-skin-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn close(a: Rgb, b: Rgb) -> bool {
        (a.r - b.r).abs() < 1e-3 && (a.g - b.g).abs() < 1e-3 && (a.b - b.b).abs() < 1e-3
    }

    fn write_skin(dir: &Path, manifest: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("skin.toml"), manifest).unwrap();
        fs::write(dir.join("style.css"), ".jg-panel { color: #fff; }").unwrap();
    }

    #[test]
    fn loads_a_valid_skin_and_defaults() {
        let root = temp_dir("valid");
        let dir = root.join("demo");
        write_skin(
            &dir,
            r##"
id = "demo"
name = "Demo"
description = "Test skin"
[background]
kind = "sunburst"
[background.dark]
base = "#0b1114"
line = "#c9a45c"
"##,
        );
        let skin = Skin::load(&dir, false).expect("valid skin");
        assert_eq!(skin.id, "demo");
        assert_eq!(skin.name, "Demo");
        assert_eq!(skin.background.kind, BackgroundKind::Sunburst);
        let style = skin.background(ResolvedTheme::Dark);
        assert!(close(style.base, Rgb::from_hex("#0b1114").unwrap()));
        assert!(close(style.line, Rgb::from_hex("#c9a45c").unwrap()));
        assert!(close(style.glow, Rgb::from_hex("#d98a4f").unwrap()));
        assert!(style.dark);
        assert_eq!(skin.fonts().len(), 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_broken_skins() {
        let root = temp_dir("broken");

        let missing_css = root.join("no-css");
        fs::create_dir_all(&missing_css).unwrap();
        fs::write(missing_css.join("skin.toml"), "id = \"no-css\"").unwrap();
        let err = Skin::load(&missing_css, false).unwrap_err();
        assert!(format!("{err:#}").contains("style.css"), "{err:#}");

        let unknown = root.join("unknown-bg");
        write_skin(
            &unknown,
            "id = \"unknown-bg\"\n[background]\nkind = \"vaporwave\"",
        );
        let err = Skin::load(&unknown, false).unwrap_err();
        assert!(format!("{err:#}").contains("unknown background kind"));

        let bad_colour = root.join("bad-colour");
        write_skin(
            &bad_colour,
            "id = \"bad\"\n[background]\nkind = \"none\"\n[background.dark]\nbase = \"blue\"",
        );
        let err = Skin::load(&bad_colour, false).unwrap_err();
        assert!(format!("{err:#}").contains("#rrggbb"));

        let escaping = root.join("escaping");
        write_skin(&escaping, "id = \"escape\"\nfonts = [\"../outside.ttf\"]");
        let err = Skin::load(&escaping, false).unwrap_err();
        assert!(format!("{err:#}").contains("inside the skin folder"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn discovers_user_skins_and_skips_duplicate_ids() {
        let root = temp_dir("discover");
        let builtin = root.join("builtin");
        let user = root.join("user");
        fs::create_dir_all(&user).unwrap();

        for id in crate::assets::builtin_ids() {
            write_skin(
                &builtin.join("skins").join(id),
                &format!("id = \"{id}\"\nname = \"{id}\" skin"),
            );
        }
        write_skin(
            &builtin.join("skins").join("deco"),
            "id = \"deco\"\nname = \"Midnight Séance\"",
        );
        write_skin(
            &user.join("glass"),
            "id = \"glass\"\nname = \"Glass Clone\"",
        );
        write_skin(&user.join("mine"), "id = \"mine\"\nname = \"My Skin\"");
        fs::create_dir_all(user.join("not-a-skin")).unwrap();

        let skins = discover_skins(&builtin, &user);
        let ids: Vec<&str> = skins.iter().map(|skin| skin.id.as_str()).collect();
        assert_eq!(ids, vec!["deco", "glass", "mine"]);
        assert!(skins[1].description.is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bundled_skins_have_manifests_and_assets() {
        for id in crate::assets::builtin_ids() {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("assets/skins")
                .join(id);
            let skin = Skin::load(&dir, true)
                .unwrap_or_else(|err| panic!("built-in skin `{id}`: {err:#}"));
            let css = fs::read_to_string(skin.style_path()).unwrap();
            let missing = missing_url_assets(&css, &skin.dir);
            assert!(missing.is_empty(), "`{id}` is missing {missing:?}");
            for font in skin.fonts() {
                assert!(font.is_file(), "missing {}", font.display());
            }
        }
    }

    #[test]
    fn detects_missing_url_assets() {
        let css = ".jg-panel { border-image-source: url(\"ui/nope.png\"); }";
        let missing = missing_url_assets(css, Path::new("/nonexistent"));
        assert_eq!(missing, vec!["`ui/nope.png`"]);

        let external = ".jg-panel { background-image: url(\"data:image/png;base64,AA==\"); }";
        assert!(missing_url_assets(external, Path::new("/nonexistent")).is_empty());
    }

    /// CSS providers require GTK to be initialized, which claims the default
    /// main context for the calling thread. Run this test on its own:
    /// `cargo test builtin_stylesheets_parse -- --ignored`.
    #[test]
    #[ignore = "initializes GTK; run alone with --ignored"]
    fn builtin_stylesheets_parse() {
        gtk4::init().expect("GTK must be available");
        let cases: [(&str, &str); 3] = [
            (
                "base",
                std::str::from_utf8(crate::assets::BASE_CSS).unwrap(),
            ),
            ("deco", include_str!("../assets/skins/deco/style.css")),
            ("glass", include_str!("../assets/skins/glass/style.css")),
        ];
        for (name, css) in cases {
            let errors = Rc::new(RefCell::new(Vec::new()));
            let provider = gtk4::CssProvider::new();
            {
                let errors = errors.clone();
                provider.connect_parsing_error(move |_, section, error| {
                    errors.borrow_mut().push(format_error(section, error))
                });
            }
            provider.load_from_data(css);
            let errors = errors.borrow();
            assert!(errors.is_empty(), "{name}.css: {}", errors.join("; "));
        }

        // Make sure the detection actually fires for a broken declaration.
        let errors = Rc::new(RefCell::new(Vec::new()));
        let provider = gtk4::CssProvider::new();
        {
            let errors = errors.clone();
            provider.connect_parsing_error(move |_, section, error| {
                errors.borrow_mut().push(format_error(section, error))
            });
        }
        provider.load_from_data(".jg-panel { nonsense: 1; }");
        assert!(!errors.borrow().is_empty());
    }
}
