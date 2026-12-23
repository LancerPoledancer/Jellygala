//! Settings overlay.
//!
//! Opened from the gear in the toolbar as an overlay on top of the app (like
//! the turntable), not a separate window. The content is rebuilt every time it
//! opens, so every value shown is current.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use gtk4::prelude::*;
use gtk4::{
    AlertDialog, Align, Box as GtkBox, Button, CheckButton, DropDown, Entry, Label, Orientation,
    PolicyType, ScrolledWindow, SpinButton,
};

use crate::config::{self, Session, MAX_CACHE_LIMIT_MB, MIN_CACHE_LIMIT_MB};
use crate::downloads::{DownloadWatch, Downloads};
use crate::lidarr;
use crate::playback_controller::PlaybackController;
use crate::skin::SkinManager;
use crate::ui::add_shortcut;
use crate::ui::offline::format_size;
use crate::ui::spawn_task;

const MIB: u64 = 1024 * 1024;

/// Gear button in the toolbar plus the overlay it toggles.
pub struct SettingsPanel {
    pub button: Button,
    pub root: GtkBox,
    opener: Rc<dyn Fn()>,
}

/// Everything the overlay's widgets need. Cloned into signal handlers; it only
/// holds weak references back to the widgets and the window, so no cycles.
#[derive(Clone)]
struct SettingsData {
    main_window: glib::WeakRef<gtk4::ApplicationWindow>,
    manager: std::rc::Weak<SkinManager>,
    controller: Rc<PlaybackController>,
    session: Session,
    on_logout: Rc<dyn Fn()>,
    downloads: Rc<Downloads>,
}

impl SettingsPanel {
    pub fn new(
        main_window: &gtk4::ApplicationWindow,
        manager: &Rc<SkinManager>,
        controller: Rc<PlaybackController>,
        session: &Session,
        on_logout: Rc<dyn Fn()>,
    ) -> Self {
        let main = glib::WeakRef::new();
        main.set(Some(main_window));
        let data = SettingsData {
            main_window: main,
            manager: Rc::downgrade(manager),
            controller,
            session: session.clone(),
            on_logout,
            downloads: Downloads::shared(),
        };
        let (root, opener) = data.build();

        let button = Button::builder()
            .icon_name("emblem-system-symbolic")
            .tooltip_text("Settings")
            .build();
        button.add_css_class("jg-icon-btn");
        {
            let opener = opener.clone();
            button.connect_clicked(move |_| opener());
        }

        Self {
            button,
            root,
            opener,
        }
    }

    /// Toggles the overlay; used by the keyboard shortcut.
    pub fn opener(&self) -> Rc<dyn Fn()> {
        self.opener.clone()
    }
}

impl SettingsData {
    /// Builds the overlay layer and the callback that opens it.
    fn build(&self) -> (GtkBox, Rc<dyn Fn()>) {
        let root = GtkBox::new(Orientation::Vertical, 0);
        root.add_css_class("jg-settings-overlay");
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.set_visible(false);

        let panel = GtkBox::new(Orientation::Vertical, 0);
        panel.add_css_class("jg-panel");
        panel.add_css_class("jg-settings-panel");
        panel.set_halign(Align::Center);
        panel.set_valign(Align::Fill);
        panel.set_vexpand(true);
        panel.set_size_request(760, -1);
        root.append(&panel);

        let header = GtkBox::new(Orientation::Horizontal, 8);
        header.add_css_class("jg-settings-header");
        let title = Label::builder()
            .label("Settings")
            .xalign(0.0)
            .hexpand(true)
            .build();
        title.add_css_class("jg-wordmark");
        let close = Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text("Close settings")
            .build();
        close.add_css_class("jg-icon-btn");
        {
            let root = root.downgrade();
            close.connect_clicked(move |_| {
                if let Some(root) = root.upgrade() {
                    root.set_visible(false);
                }
            });
        }
        header.append(&title);
        header.append(&close);
        panel.append(&header);

        let scrolled = ScrolledWindow::new();
        scrolled.set_policy(PolicyType::Never, PolicyType::Automatic);
        scrolled.set_vexpand(true);
        let content = GtkBox::new(Orientation::Vertical, 0);
        content.add_css_class("jg-settings-content");
        scrolled.set_child(Some(&content));
        panel.append(&scrolled);

        // Tear the sections down when the overlay closes so their live
        // subscriptions and refresh timers end with it. Deferred: a section
        // callback (e.g. Log out) may be what hides the overlay. A generation
        // check keeps a fast close-and-reopen from clearing the new sections.
        let generation = Rc::new(std::cell::Cell::new(0u64));
        {
            let content = content.downgrade();
            let generation_for_hide = generation.clone();
            root.connect_hide(move |_| {
                let content = content.clone();
                let expected = generation_for_hide.get();
                let generation = generation_for_hide.clone();
                glib::idle_add_local_once(move || {
                    if generation.get() != expected {
                        return;
                    }
                    if let Some(content) = content.upgrade() {
                        while let Some(child) = content.first_child() {
                            content.remove(&child);
                        }
                    }
                });
            });
        }

        // A click on the dimmed area outside the panel closes the overlay.
        {
            let root_weak = root.downgrade();
            let panel_weak = panel.downgrade();
            let gesture = gtk4::GestureClick::new();
            gesture.connect_pressed(move |_, _, x, y| {
                let (Some(root), Some(panel)) = (root_weak.upgrade(), panel_weak.upgrade()) else {
                    return;
                };
                // Compare against the panel's allocation instead of asking
                // `is_ancestor`: its argument order is the reverse of what the
                // method name suggests (it walks up from `self`).
                let bounds = panel.allocation();
                let inside = x >= f64::from(bounds.x())
                    && x < f64::from(bounds.x() + bounds.width())
                    && y >= f64::from(bounds.y())
                    && y < f64::from(bounds.y() + bounds.height());
                if !inside {
                    root.set_visible(false);
                }
            });
            root.add_controller(gesture);
        }
        {
            let shortcuts = gtk4::ShortcutController::new();
            {
                let root = root.downgrade();
                add_shortcut(&shortcuts, "Escape", move || {
                    if let Some(root) = root.upgrade() {
                        root.set_visible(false);
                    }
                });
            }
            root.add_controller(shortcuts);
        }

        let opener = {
            let data = self.clone();
            let root = root.downgrade();
            let content = content.downgrade();
            let close = close.downgrade();
            let generation = generation.clone();
            Rc::new(move || {
                let (Some(root), Some(content)) = (root.upgrade(), content.upgrade()) else {
                    return;
                };
                if root.is_visible() {
                    root.set_visible(false);
                    return;
                }
                generation.set(generation.get().wrapping_add(1));
                while let Some(child) = content.first_child() {
                    content.remove(&child);
                }
                data.fill(&content, &root);
                root.set_visible(true);
                if let Some(close) = close.upgrade() {
                    close.grab_focus();
                }
            })
        };
        (root, opener)
    }

    /// Rebuilds the settings sections inside the overlay.
    fn fill(&self, content: &GtkBox, root: &GtkBox) {
        content.append(&self.appearance_section());
        content.append(&self.playback_section());
        content.append(&self.audio_section());
        content.append(&self.cache_section());
        content.append(&self.downloads_section());
        content.append(&self.requests_section());
        content.append(&self.shortcuts_section());
        content.append(&self.account_section(root));

        let about = Label::builder()
            .label(format!(
                "Jellygala {} · a Jellyfin music player",
                env!("CARGO_PKG_VERSION")
            ))
            .xalign(0.0)
            .build();
        about.add_css_class("jg-settings-note");
        content.append(&about);
    }

    // ----- appearance -----

    fn appearance_section(&self) -> GtkBox {
        let (section, body) = section("Appearance");
        let Some(manager) = self.manager.upgrade() else {
            body.append(&note("The skin manager is unavailable."));
            return section;
        };
        let state = manager.state();

        let mut group: Option<CheckButton> = None;
        for skin in &state.skins {
            let check = CheckButton::with_label(&skin.name);
            check.add_css_class("jg-settings-check");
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
            let manager = Rc::downgrade(&manager);
            let id = skin.id.clone();
            check.connect_toggled(move |check| {
                if !check.is_active() {
                    return;
                }
                if let Some(manager) = manager.upgrade() {
                    manager.set_skin(&id);
                }
            });
            body.append(&check);
        }

        let actions = GtkBox::new(Orientation::Horizontal, 8);
        let reload = Button::with_label("Reload skin");
        reload.add_css_class("jg-btn");
        {
            let manager = manager.clone();
            reload.connect_clicked(move |_| manager.reload());
        }
        let folder = Button::with_label("Open skins folder");
        folder.add_css_class("jg-btn");
        {
            let manager = manager.clone();
            folder.connect_clicked(move |_| manager.open_skins_folder());
        }
        actions.append(&reload);
        actions.append(&folder);
        body.append(&actions);
        section
    }

    // ----- playback -----

    fn playback_section(&self) -> GtkBox {
        let (section, body) = section("Playback");
        let settings = config::load_settings();

        let remember = CheckButton::with_label("Remember the queue and position");
        remember.add_css_class("jg-settings-check");
        remember.set_tooltip_text(Some("Restore the last queue when Jellygala starts"));
        remember.set_active(settings.remember_session);
        {
            let controller = self.controller.clone();
            remember.connect_toggled(move |check| {
                let enabled = check.is_active();
                save(|settings| settings.remember_session = enabled);
                controller.set_remember_session(enabled);
            });
        }
        body.append(&remember);

        let scrobble = CheckButton::with_label("Report plays to Jellyfin");
        scrobble.add_css_class("jg-settings-check");
        scrobble.set_tooltip_text(Some(
            "Send now-playing, progress, and scrobbles for played tracks",
        ));
        scrobble.set_active(settings.scrobble);
        {
            let controller = self.controller.clone();
            scrobble.connect_toggled(move |check| {
                let enabled = check.is_active();
                save(|settings| settings.scrobble = enabled);
                controller.set_scrobbling(enabled);
            });
        }
        body.append(&scrobble);

        let crossfade = DropDown::from_strings(&["Off", "2 seconds", "4 seconds", "6 seconds"]);
        let index = match settings.crossfade_secs {
            0 => 0,
            1..=2 => 1,
            3..=4 => 2,
            _ => 3,
        };
        crossfade.set_selected(index);
        crossfade.set_tooltip_text(Some("Fade the end of a track out and the next one in"));
        {
            let controller = self.controller.clone();
            crossfade.connect_selected_notify(move |drop| {
                let seconds = [0u64, 2, 4, 6][drop.selected().min(3) as usize];
                save(|settings| settings.crossfade_secs = seconds);
                controller.set_crossfade(seconds);
            });
        }
        body.append(&value_row("Crossfade", &crossfade));
        section
    }

    // ----- audio output -----

    fn audio_section(&self) -> GtkBox {
        let (section, body) = section("Audio output");
        let current = config::load_settings().audio_device;
        let devices = crate::player::audio_devices();
        let has_current = devices.iter().any(|device| device.name == current);

        let default = CheckButton::with_label("System default");
        default.add_css_class("jg-settings-check");
        default.set_active(current.is_empty() || !has_current);
        {
            let controller = self.controller.clone();
            default.connect_toggled(move |check| {
                if !check.is_active() {
                    return;
                }
                save(|settings| settings.audio_device.clear());
                if let Err(err) = controller.set_audio_device(None) {
                    eprintln!("warning: could not switch to the default audio output: {err:#}");
                }
            });
        }
        body.append(&default);

        for device in devices {
            let name = device.name.clone();
            let check = CheckButton::with_label(&name);
            check.add_css_class("jg-settings-check");
            check.set_group(Some(&default));
            check.set_active(name == current);
            {
                let controller = self.controller.clone();
                let saved_name = name.clone();
                let device = device.device;
                check.connect_toggled(move |check| {
                    if !check.is_active() {
                        return;
                    }
                    save(|settings| settings.audio_device = saved_name.clone());
                    if let Err(err) = controller.set_audio_device(Some(&device)) {
                        eprintln!("warning: could not switch audio output: {err:#}");
                    }
                });
            }
            body.append(&check);
        }
        if !has_current && !current.is_empty() {
            body.append(&note(&format!(
                "The saved device “{current}” is not connected; using the system default."
            )));
        }
        section
    }

    // ----- keyboard shortcuts -----

    fn shortcuts_section(&self) -> GtkBox {
        let (section, body) = section("Keyboard shortcuts");
        for (keys, action) in [
            ("Space", "Play / pause"),
            ("Ctrl+,", "Open settings"),
            ("Ctrl+← / →", "Previous / next track"),
            ("Ctrl+↑ / ↓", "Volume up / down"),
            ("Ctrl+L", "Focus the search field"),
            ("Esc", "Close settings"),
        ] {
            body.append(&shortcut_row(keys, action));
        }
        section
    }

    // ----- replay cache -----

    fn cache_section(&self) -> GtkBox {
        let (section, body) = section("Song cache");
        let cache = self.controller.audio_cache();

        let usage = Label::builder().label("").xalign(0.0).wrap(true).build();
        usage.add_css_class("jg-settings-value");

        let open = Button::with_label("Open");
        open.add_css_class("jg-btn");
        {
            let path = cache.root().to_path_buf();
            let usage = usage.downgrade();
            open.connect_clicked(move |_| {
                if let Err(err) = open_path(&path) {
                    if let Some(usage) = usage.upgrade() {
                        usage.set_label(&format!("Could not open the cache folder: {err}"));
                    }
                }
            });
        }
        body.append(&path_row(
            "Location",
            &cache.root().display().to_string(),
            &open,
        ));
        body.append(&usage);

        let update_usage = {
            let cache = cache.clone();
            let usage = usage.downgrade();
            move || {
                if let Some(usage) = usage.upgrade() {
                    let (bytes, files) = cache.usage();
                    usage.set_label(&format!(
                        "{} in use across {} cached track{} · budget {}",
                        format_size(bytes),
                        files,
                        if files == 1 { "" } else { "s" },
                        format_size(cache.max_bytes())
                    ));
                }
            }
        };
        update_usage();
        // Playback keeps caching in the background, so keep the number live
        // while the overlay is open; the source ends with the label.
        {
            let update_usage = update_usage.clone();
            let usage = usage.downgrade();
            glib::timeout_add_local(std::time::Duration::from_secs(2), move || {
                if usage.upgrade().is_none() {
                    return glib::ControlFlow::Break;
                }
                update_usage();
                glib::ControlFlow::Continue
            });
        }

        let limit =
            SpinButton::with_range(MIN_CACHE_LIMIT_MB as f64, MAX_CACHE_LIMIT_MB as f64, 128.0);
        limit.add_css_class("jg-settings-limit");
        limit.set_value((cache.max_bytes() / MIB).max(1) as f64);
        limit.set_tooltip_text(Some(
            "How much disk the replay cache may use. Downloads are stored separately.",
        ));
        {
            let cache = cache.clone();
            let update_usage = update_usage.clone();
            let usage = usage.downgrade();
            limit.connect_value_changed(move |limit| {
                let mib = limit.value() as u64;
                match config::update_settings(|settings| settings.cache_limit_mb = mib) {
                    Ok(settings) => {
                        cache.set_max_bytes(settings.cache_limit_mb.saturating_mul(MIB));
                        update_usage();
                    }
                    Err(err) => {
                        if let Some(usage) = usage.upgrade() {
                            usage.set_label(&format!("Could not save the cache limit: {err:#}"));
                        }
                    }
                }
            });
        }
        let limit_row = GtkBox::new(Orientation::Horizontal, 8);
        let limit_label = Label::builder()
            .label("Storage limit")
            .xalign(0.0)
            .hexpand(true)
            .build();
        limit_label.add_css_class("jg-settings-label");
        let unit = Label::new(Some("MiB"));
        unit.add_css_class("jg-settings-value");
        limit_row.append(&limit_label);
        limit_row.append(&limit);
        limit_row.append(&unit);
        body.append(&limit_row);

        let clear = Button::with_label("Clear cache");
        clear.add_css_class("jg-btn");
        {
            let cache = cache.clone();
            let update_usage = update_usage.clone();
            clear.connect_clicked(move |_| {
                cache.clear();
                update_usage();
            });
        }
        body.append(&clear);

        let hint = note(
            "Played tracks are cached here so replays, seeks, and speed changes run from disk. \
             The cache is disposable and evicts the least recently used tracks.",
        );
        body.append(&hint);
        section
    }

    // ----- downloads -----

    fn downloads_section(&self) -> GtkBox {
        let (section, body) = section("Downloads");
        let downloads = self.downloads.clone();

        let usage = Label::builder().label("").xalign(0.0).wrap(true).build();
        usage.add_css_class("jg-settings-value");

        let open = Button::with_label("Open");
        open.add_css_class("jg-btn");
        {
            let downloads = downloads.clone();
            open.connect_clicked(move |_| crate::ui::open_downloads_folder(&downloads));
        }
        body.append(&path_row(
            "Location",
            &downloads.root().display().to_string(),
            &open,
        ));
        body.append(&usage);

        let refresh = {
            let downloads = downloads.clone();
            let usage = usage.downgrade();
            move || {
                if let Some(usage) = usage.upgrade() {
                    let (bytes, count) = downloads.usage();
                    let active = downloads.active_count();
                    let suffix = if active > 0 {
                        format!(" · {active} downloading")
                    } else {
                        String::new()
                    };
                    usage.set_label(&format!(
                        "{} in {} downloaded track{}{}",
                        format_size(bytes),
                        count,
                        if count == 1 { "" } else { "s" },
                        suffix
                    ));
                }
            }
        };
        refresh();
        let watch = downloads.watch(refresh);
        keep_watch_with(&usage, watch);

        let quality = DropDown::from_strings(&["Original", "320 kbps", "192 kbps", "128 kbps"]);
        let qualities = ["original", "320", "192", "128"];
        let current = config::load_settings().download_quality;
        let index = qualities
            .iter()
            .position(|quality| *quality == current)
            .unwrap_or(0);
        quality.set_selected(index as u32);
        quality.set_tooltip_text(Some(
            "Bitrate for new downloads. Lower bitrates are transcoded by the server to save space.",
        ));
        quality.connect_selected_notify(move |drop| {
            let quality = qualities[drop.selected().min(3) as usize];
            save(|settings| settings.download_quality = quality.to_string());
        });
        body.append(&value_row("Download quality", &quality));

        let remove = Button::with_label("Remove all downloads");
        remove.add_css_class("jg-btn");
        remove.add_css_class("jg-btn-danger");
        {
            let downloads = downloads.clone();
            let main_window = self.main_window.upgrade();
            remove.connect_clicked(move |_| {
                let Some(parent) = main_window.as_ref() else {
                    return;
                };
                let dialog = AlertDialog::builder()
                    .modal(true)
                    .message("Remove all downloads?")
                    .detail("Every downloaded track is deleted from disk. The replay cache is not touched.")
                    .buttons(["Cancel", "Remove"])
                    .cancel_button(0)
                    .default_button(0)
                    .build();
                let downloads = downloads.clone();
                dialog.choose(Some(parent), None::<&gtk4::gio::Cancellable>, move |choice| {
                    if matches!(choice, Ok(1)) {
                        downloads.clear();
                    }
                });
            });
        }
        body.append(&remove);

        let hint =
            note("Downloaded tracks are kept until you remove them and play without a connection.");
        body.append(&hint);
        section
    }

    // ----- music requests -----

    fn requests_section(&self) -> GtkBox {
        let (section, body) = section("Music requests");
        let settings = config::load_settings();

        let url = Entry::new();
        url.set_placeholder_text(Some("http://192.168.1.174:8686"));
        url.set_text(&settings.lidarr_url);
        url.set_hexpand(true);
        url.set_tooltip_text(Some("Where Lidarr runs"));
        debounce_entry(&url, |value| save(|settings| settings.lidarr_url = value));
        body.append(&value_row("Lidarr URL", &url));

        let key = Entry::new();
        key.set_placeholder_text(Some("API key"));
        key.set_text(&settings.lidarr_api_key);
        key.set_visibility(false);
        key.set_hexpand(true);
        key.set_tooltip_text(Some("From Lidarr: Settings → General → Security"));
        debounce_entry(&key, |value| {
            save(|settings| settings.lidarr_api_key = value)
        });
        body.append(&value_row("API key", &key));

        let test = Button::with_label("Test connection");
        test.add_css_class("jg-btn");
        let test_status = Label::builder().label("").xalign(0.0).wrap(true).build();
        test_status.add_css_class("jg-settings-note");
        test_status.set_visible(false);
        {
            let url = url.clone();
            let key = key.clone();
            let test_status = test_status.downgrade();
            test.connect_clicked(move |test| {
                let Some(status) = test_status.upgrade() else {
                    return;
                };
                test.set_sensitive(false);
                status.set_label("Checking…");
                status.set_visible(true);
                let client = lidarr::Client::new(&url.text(), &key.text());
                let test_done = test.downgrade();
                let status_done = status.downgrade();
                spawn_task(
                    async move {
                        match client {
                            Ok(client) => client.system_status().await.map(|status| status.version),
                            Err(err) => Err(err),
                        }
                    },
                    move |result| {
                        if let Some(test) = test_done.upgrade() {
                            test.set_sensitive(true);
                        }
                        let Some(status) = status_done.upgrade() else {
                            return;
                        };
                        match result {
                            Ok(version) if !version.is_empty() => {
                                status.set_label(&format!("Connected to Lidarr {version}."))
                            }
                            Ok(_) => status.set_label("Connected to Lidarr."),
                            Err(err) => {
                                status.set_label(&format!("Could not reach Lidarr: {err:#}"))
                            }
                        }
                    },
                );
            });
        }
        body.append(&test);
        body.append(&test_status);

        let folder_holder = GtkBox::new(Orientation::Vertical, 0);
        let quality_holder = GtkBox::new(Orientation::Vertical, 0);
        let metadata_holder = GtkBox::new(Orientation::Vertical, 0);
        body.append(&value_row("Root folder", &folder_holder));
        body.append(&value_row("Quality profile", &quality_holder));
        body.append(&value_row("Metadata profile", &metadata_holder));

        let profiles_status = note("");
        profiles_status.set_visible(false);
        body.append(&profiles_status);

        if let Some(client) = lidarr::Client::from_settings(&settings) {
            let folder_weak = folder_holder.downgrade();
            let quality_weak = quality_holder.downgrade();
            let metadata_weak = metadata_holder.downgrade();
            let status_weak = profiles_status.downgrade();
            spawn_task(
                async move {
                    tokio::try_join!(
                        client.root_folders(),
                        client.quality_profiles(),
                        client.metadata_profiles(),
                    )
                },
                move |result| match result {
                    Ok((folders, qualities, metadatas)) => {
                        let settings = config::load_settings();
                        if let Some(holder) = folder_weak.upgrade() {
                            let entries: Vec<(String, String)> = folders
                                .iter()
                                .map(|folder| (folder.path.clone(), folder.path.clone()))
                                .collect();
                            let selected = entries
                                .iter()
                                .position(|(_, path)| *path == settings.lidarr_root_folder)
                                .unwrap_or(0);
                            fill_dropdown(&holder, entries, selected, |path| {
                                save(|settings| settings.lidarr_root_folder = path)
                            });
                        }
                        if let Some(holder) = quality_weak.upgrade() {
                            let entries: Vec<(String, i64)> = qualities
                                .iter()
                                .map(|profile| (profile.name.clone(), profile.id))
                                .collect();
                            let selected = entries
                                .iter()
                                .position(|(_, id)| *id == settings.lidarr_quality_profile)
                                .unwrap_or(0);
                            fill_dropdown(&holder, entries, selected, |id| {
                                save(|settings| settings.lidarr_quality_profile = id)
                            });
                        }
                        if let Some(holder) = metadata_weak.upgrade() {
                            let entries: Vec<(String, i64)> = metadatas
                                .iter()
                                .map(|profile| (profile.name.clone(), profile.id))
                                .collect();
                            let selected = entries
                                .iter()
                                .position(|(_, id)| *id == settings.lidarr_metadata_profile)
                                .unwrap_or(0);
                            fill_dropdown(&holder, entries, selected, |id| {
                                save(|settings| settings.lidarr_metadata_profile = id)
                            });
                        }
                    }
                    Err(err) => {
                        if let Some(status) = status_weak.upgrade() {
                            status.set_label(&format!(
                                "Could not load the Lidarr library settings: {err:#}"
                            ));
                            status.set_visible(true);
                        }
                    }
                },
            );
        } else {
            profiles_status.set_label("Connect Lidarr above to choose the request defaults.");
            profiles_status.set_visible(true);
        }

        body.append(&note(
            "Requests are sent to Lidarr and appear in Jellyfin once the library scans the download.",
        ));
        section
    }

    // ----- account -----

    fn account_section(&self, root: &GtkBox) -> GtkBox {
        let (section, body) = section("Account");

        let server = Label::builder()
            .label(&self.session.server_url)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .build();
        server.add_css_class("jg-settings-value");
        body.append(&value_row("Server", &server));

        let user = Label::builder()
            .label(if self.session.username.is_empty() {
                self.session.user_id.as_str()
            } else {
                self.session.username.as_str()
            })
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .build();
        user.add_css_class("jg-settings-value");
        body.append(&value_row("Signed in as", &user));

        let logout = Button::with_label("Log out");
        logout.add_css_class("jg-btn");
        {
            let root = root.downgrade();
            let on_logout = self.on_logout.clone();
            logout.connect_clicked(move |_| {
                if let Some(root) = root.upgrade() {
                    root.set_visible(false);
                }
                on_logout();
            });
        }
        body.append(&logout);
        section
    }
}

/// Keeps a download subscription alive with the usage label, releasing it
/// when the label is destroyed (the overlay content is rebuilt on each open).
fn keep_watch_with(label: &Label, watch: DownloadWatch) {
    let slot = Rc::new(RefCell::new(Some(watch)));
    label.connect_destroy(move |_| {
        slot.borrow_mut().take();
    });
}

fn section(title: &str) -> (GtkBox, GtkBox) {
    let outer = GtkBox::new(Orientation::Vertical, 6);
    outer.add_css_class("jg-settings-section");
    let heading = Label::builder().label(title).xalign(0.0).build();
    heading.add_css_class("jg-settings-heading");
    let body = GtkBox::new(Orientation::Vertical, 8);
    body.add_css_class("jg-settings-body");
    outer.append(&heading);
    outer.append(&body);
    (outer, body)
}

fn value_row(label: &str, value: &impl IsA<gtk4::Widget>) -> GtkBox {
    let row = GtkBox::new(Orientation::Horizontal, 10);
    row.add_css_class("jg-settings-row");
    let text = Label::builder().label(label).xalign(0.0).build();
    text.add_css_class("jg-settings-label");
    row.append(&text);
    row.append(value);
    row
}

fn path_row(label: &str, path: &str, action: &Button) -> GtkBox {
    let row = GtkBox::new(Orientation::Horizontal, 10);
    row.add_css_class("jg-settings-row");
    let text = Label::builder()
        .label(label)
        .xalign(0.0)
        .valign(gtk4::Align::Center)
        .build();
    text.add_css_class("jg-settings-label");
    let value = Label::builder()
        .label(path)
        .xalign(0.0)
        .hexpand(true)
        .selectable(true)
        .ellipsize(gtk4::pango::EllipsizeMode::Middle)
        .valign(gtk4::Align::Center)
        .build();
    value.add_css_class("jg-settings-path");
    row.append(&text);
    row.append(&value);
    row.append(action);
    row
}

fn note(text: &str) -> Label {
    let label = Label::builder().label(text).xalign(0.0).wrap(true).build();
    label.add_css_class("jg-settings-note");
    label
}

fn shortcut_row(keys: &str, action: &str) -> GtkBox {
    let row = GtkBox::new(Orientation::Horizontal, 10);
    row.add_css_class("jg-settings-row");
    let label = Label::builder()
        .label(action)
        .xalign(0.0)
        .hexpand(true)
        .build();
    label.add_css_class("jg-settings-label");
    let key = Label::new(Some(keys));
    key.add_css_class("jg-settings-key");
    row.append(&label);
    row.append(&key);
    row
}

/// Persists one setting, reporting failures on stderr.
fn save(update: impl FnOnce(&mut config::Settings)) {
    if let Err(err) = config::update_settings(update) {
        eprintln!("warning: could not save settings: {err:#}");
    }
}

/// Runs `action` once, `delay` after the last schedule. A newer schedule
/// replaces the pending one.
fn debounce(
    slot: &Rc<RefCell<Option<glib::SourceId>>>,
    delay: Duration,
    action: impl Fn() + 'static,
) {
    if let Some(source) = slot.borrow_mut().take() {
        source.remove();
    }
    let slot_for_timeout = slot.clone();
    let id = glib::timeout_add_local(delay, move || {
        slot_for_timeout.borrow_mut().take();
        action();
        glib::ControlFlow::Break
    });
    *slot.borrow_mut() = Some(id);
}

/// Persists an entry's text a moment after typing stops.
fn debounce_entry(entry: &Entry, on_change: impl Fn(String) + 'static) {
    let slot: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let on_change = Rc::new(on_change);
    entry.connect_changed(move |entry| {
        let value = entry.text().to_string();
        let on_change = on_change.clone();
        debounce(&slot, Duration::from_millis(400), move || {
            on_change(value.clone())
        });
    });
}

/// Replaces a holder's content with a dropdown of `entries`, preselecting
/// `selected` and persisting the chosen value through `on_select`.
fn fill_dropdown<T: Clone + 'static>(
    holder: &GtkBox,
    entries: Vec<(String, T)>,
    selected: usize,
    on_select: impl Fn(T) + 'static,
) {
    if entries.is_empty() {
        return;
    }
    let labels: Vec<&str> = entries.iter().map(|(label, _)| label.as_str()).collect();
    let dropdown = DropDown::from_strings(&labels);
    let index = selected.min(entries.len() - 1);
    dropdown.set_selected(index as u32);
    let on_select = Rc::new(on_select);
    // The displayed value is the effective one, even before the user touches
    // the dropdown: a freshly opened settings page otherwise shows Lidarr's
    // defaults without them being saved.
    if let Some((_, value)) = entries.get(index) {
        on_select(value.clone());
    }
    {
        let entries = entries.clone();
        let on_select = on_select.clone();
        dropdown.connect_selected_notify(move |dropdown| {
            if let Some((_, value)) = entries.get(dropdown.selected() as usize) {
                on_select(value.clone());
            }
        });
    }
    while let Some(child) = holder.first_child() {
        holder.remove(&child);
    }
    holder.append(&dropdown);
}

/// Opens `path` in the user's file manager.
fn open_path(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|err| format!("{err}"))?;
    let uri = gtk4::gio::File::for_path(path).uri();
    gtk4::gio::AppInfo::launch_default_for_uri(&uri, None::<&gtk4::gio::AppLaunchContext>)
        .map_err(|err| err.to_string())
}
