//! Persistent left navigation rail: search, top-level views, and playlists.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{
    Box as GtkBox, Button, Entry, Image, Label, Orientation, PolicyType, Popover, ScrolledWindow,
};

use crate::jellyfin::api;
use crate::jellyfin::client::{Client, Unauthorized};
use crate::ui::nav::{Navigator, PlaylistRef, Route, Section};
use crate::ui::Notice;

pub struct Sidebar {
    pub root: GtkBox,
    nav_buttons: RefCell<Vec<(Section, Button)>>,
    playlist_buttons: Rc<RefCell<Vec<(String, Button)>>>,
    active_section: Rc<RefCell<Option<Section>>>,
    playlist_box: GtkBox,
    playlists_generation: Rc<Cell<u64>>,
    client: Client,
    nav: Rc<Navigator>,
    on_logout: Rc<dyn Fn()>,
    notice: Notice,
}

impl Sidebar {
    pub fn new(
        nav: Rc<Navigator>,
        client: Client,
        on_logout: Rc<dyn Fn()>,
        notice: Notice,
    ) -> Rc<Self> {
        let root = GtkBox::new(Orientation::Vertical, 0);
        root.add_css_class("jg-sidebar");
        root.set_size_request(252, -1);
        // Hexpanding children (the list) would otherwise make the whole
        // sidebar compute as expandable and split the window 50/50.
        root.set_hexpand(false);
        root.set_hexpand_set(true);
        root.set_vexpand(true);
        root.set_valign(gtk4::Align::Fill);

        let (list, nav_buttons, playlist_box) = Self::nav_content(&nav);
        let scrolled = ScrolledWindow::new();
        scrolled.set_policy(PolicyType::Never, PolicyType::Automatic);
        // A classic scrollbar (not the hover-only overlay) so a long list of
        // playlists visibly overflows instead of just getting cut off.
        scrolled.set_overlay_scrolling(false);
        scrolled.set_vexpand(true);
        scrolled.set_hexpand(true);
        scrolled.set_child(Some(&list));
        root.append(&scrolled);

        let sidebar = Rc::new(Self {
            root,
            nav_buttons: RefCell::new(nav_buttons),
            playlist_buttons: Rc::new(RefCell::new(Vec::new())),
            active_section: Rc::new(RefCell::new(None)),
            playlist_box,
            playlists_generation: Rc::new(Cell::new(0)),
            client,
            nav,
            on_logout,
            notice,
        });

        sidebar.load_playlists();
        sidebar
    }

    fn nav_content(nav: &Rc<Navigator>) -> (GtkBox, Vec<(Section, Button)>, GtkBox) {
        let list = GtkBox::new(Orientation::Vertical, 4);
        list.add_css_class("jg-sidebar-list");
        let mut buttons = Vec::new();

        let heading = |text: &str| {
            let label = Label::builder().label(text).xalign(0.0).build();
            label.add_css_class("jg-sidebar-heading");
            label
        };

        list.append(&heading("LISTEN"));
        let home = Self::nav_button("go-home-symbolic", "Home", nav, Route::Home);
        buttons.push((Section::Home, home.clone()));
        list.append(&home);

        let recent = Self::nav_button(
            "document-open-recent-symbolic",
            "Recently Played",
            nav,
            Route::RecentlyPlayed,
        );
        buttons.push((Section::RecentlyPlayed, recent.clone()));
        list.append(&recent);

        // Text glyph rather than a themed icon: the Adwaita heart is a
        // full-colour red and cannot be tinted, while "♥" follows the CSS
        // colour like the hearts on track rows.
        let heart = Label::builder().label("♥").xalign(0.5).build();
        heart.add_css_class("jg-nav-icon");
        heart.add_css_class("jg-nav-heart");
        let liked_songs = Self::nav_button_with(&heart, "Liked Songs", nav, Route::LikedSongs);
        buttons.push((Section::LikedSongs, liked_songs.clone()));
        list.append(&liked_songs);

        let liked_albums = Self::nav_button(
            "media-optical-symbolic",
            "Liked Albums",
            nav,
            Route::LikedAlbums,
        );
        buttons.push((Section::LikedAlbums, liked_albums.clone()));
        list.append(&liked_albums);

        list.append(&heading("LIBRARY"));
        let artists = Self::nav_button("avatar-default-symbolic", "Artists", nav, Route::Artists);
        buttons.push((Section::Artists, artists.clone()));
        list.append(&artists);

        let albums = Self::nav_button(
            "media-optical-cd-audio-symbolic",
            "Albums",
            nav,
            Route::Albums,
        );
        buttons.push((Section::Albums, albums.clone()));
        list.append(&albums);

        let discover = Self::nav_button("system-search-symbolic", "Discover", nav, Route::Discover);
        buttons.push((Section::Discover, discover.clone()));
        list.append(&discover);

        let requests = Self::nav_button("folder-remote-symbolic", "Requests", nav, Route::Requests);
        buttons.push((Section::Requests, requests.clone()));
        list.append(&requests);

        let downloads = Self::nav_button(
            "folder-download-symbolic",
            "Downloads",
            nav,
            Route::Downloads,
        );
        buttons.push((Section::Downloads, downloads.clone()));
        list.append(&downloads);

        list.append(&heading("PLAYLISTS"));
        let playlist_box = GtkBox::new(Orientation::Vertical, 4);
        playlist_box.add_css_class("jg-sidebar-playlist-list");
        list.append(&playlist_box);

        (list, buttons, playlist_box)
    }

    fn nav_button(icon_name: &str, label: &str, nav: &Rc<Navigator>, route: Route) -> Button {
        let icon = Image::from_icon_name(icon_name);
        icon.add_css_class("jg-nav-icon");
        Self::nav_button_with(&icon, label, nav, route)
    }

    fn nav_button_with(
        icon: &impl IsA<gtk4::Widget>,
        label: &str,
        nav: &Rc<Navigator>,
        route: Route,
    ) -> Button {
        let button = Button::new();
        button.add_css_class("jg-nav-btn");
        button.set_halign(gtk4::Align::Fill);

        let body = GtkBox::new(Orientation::Horizontal, 13);
        let text = Label::builder()
            .label(label)
            .xalign(0.0)
            .hexpand(true)
            .build();
        text.add_css_class("jg-nav-label");
        body.append(icon);
        body.append(&text);
        button.set_child(Some(&body));

        let section = match route {
            Route::Home => Section::Home,
            Route::Search => Section::Search,
            Route::RecentlyPlayed => Section::RecentlyPlayed,
            Route::LikedSongs => Section::LikedSongs,
            Route::LikedAlbums => Section::LikedAlbums,
            Route::Artists => Section::Artists,
            Route::Albums => Section::Albums,
            Route::Downloads => Section::Downloads,
            Route::Discover => Section::Discover,
            Route::Requests => Section::Requests,
            _ => Section::Home,
        };
        {
            let nav = nav.clone();
            button.connect_clicked(move |_| nav.open_root(route.clone(), section.clone()));
        }
        button
    }

    pub fn set_active(&self, section: &Section) {
        *self.active_section.borrow_mut() = Some(section.clone());
        apply_active(
            self.active_section.borrow().as_ref(),
            &self.nav_buttons.borrow(),
            &self.playlist_buttons.borrow(),
        );
    }

    pub fn load_playlists(self: &Rc<Self>) {
        let generation = self.playlists_generation.get().wrapping_add(1);
        self.playlists_generation.set(generation);

        let client = self.client.clone();
        let nav = self.nav.clone();
        let on_logout = self.on_logout.clone();
        let notice = self.notice.clone();
        let playlist_box = self.playlist_box.downgrade();
        let playlist_buttons = self.playlist_buttons.clone();
        let generation_slot = self.playlists_generation.clone();
        let active_section = self.active_section.clone();
        let weak_self = Rc::downgrade(self);

        crate::ui::spawn_task(
            async move { api::get_playlists(&client).await },
            move |result| {
                if generation_slot.get() != generation {
                    return;
                }
                let Some(box_weak) = playlist_box.upgrade() else {
                    return;
                };
                while let Some(child) = box_weak.first_child() {
                    box_weak.remove(&child);
                }
                playlist_buttons.borrow_mut().clear();
                let placeholder = |text: &str| {
                    let label = Label::builder().label(text).xalign(0.0).wrap(true).build();
                    label.add_css_class("jg-sidebar-empty");
                    label
                };
                match result {
                    Ok(playlists) => {
                        if playlists.is_empty() {
                            box_weak.append(&placeholder("No playlists"));
                        } else {
                            for playlist in playlists {
                                let button =
                                    Self::playlist_button(&nav, &playlist.name, &playlist.id);
                                playlist_buttons
                                    .borrow_mut()
                                    .push((playlist.id.clone(), button.clone()));
                                box_weak.append(&button);
                            }
                            apply_active(
                                active_section.borrow().as_ref(),
                                &[],
                                &playlist_buttons.borrow(),
                            );
                        }
                    }
                    Err(err) => {
                        if err.downcast_ref::<Unauthorized>().is_some() {
                            on_logout();
                            return;
                        }
                        box_weak.append(&placeholder("Playlists unavailable"));
                        let message = format!("Could not load playlists: {err:#}");
                        notice(Some(&message));
                    }
                }
                // Creation lives at the bottom of the section so it is
                // reachable whether the server has playlists or not.
                if let Some(sidebar) = weak_self.upgrade() {
                    box_weak.append(&sidebar.new_playlist_button());
                }
            },
        );
    }

    fn new_playlist_button(self: &Rc<Self>) -> Button {
        let button = Button::new();
        button.add_css_class("jg-nav-btn");
        button.add_css_class("jg-playlist-new");

        let body = GtkBox::new(Orientation::Horizontal, 13);
        let icon = Image::from_icon_name("list-add-symbolic");
        icon.add_css_class("jg-nav-icon");
        let text = Label::builder()
            .label("New playlist")
            .xalign(0.0)
            .hexpand(true)
            .build();
        text.add_css_class("jg-nav-label");
        body.append(&icon);
        body.append(&text);
        button.set_child(Some(&body));

        let popover = Popover::new();
        popover.add_css_class("jg-menu");
        popover.set_parent(&button);

        let form = GtkBox::new(Orientation::Vertical, 6);
        let entry = Entry::new();
        entry.set_placeholder_text(Some("Playlist name"));
        let create = Button::with_label("Create");
        create.add_css_class("jg-btn");
        create.add_css_class("jg-btn-primary");
        form.append(&entry);
        form.append(&create);
        popover.set_child(Some(&form));

        {
            let popover = popover.clone();
            button.connect_clicked(move |_| popover.popup());
        }
        {
            let popover = popover.downgrade();
            button.connect_destroy(move |_| {
                if let Some(popover) = popover.upgrade() {
                    popover.unparent();
                }
            });
        }
        {
            let client = self.client.clone();
            let notice = self.notice.clone();
            let on_logout = self.on_logout.clone();
            let weak_self = Rc::downgrade(self);
            let entry = entry.clone();
            let popover = popover.downgrade();
            create.connect_clicked(move |_| {
                let name = entry.text().to_string();
                let name = name.trim();
                if name.is_empty() {
                    return;
                }
                let name = name.to_string();
                if let Some(popover) = popover.upgrade() {
                    popover.popdown();
                }
                let client = client.clone();
                let notice = notice.clone();
                let on_logout = on_logout.clone();
                let weak_self = weak_self.clone();
                crate::ui::spawn_task(
                    async move { api::create_playlist(&client, &name, &[]).await },
                    move |result| match result {
                        Ok(_) => {
                            if let Some(sidebar) = weak_self.upgrade() {
                                sidebar.load_playlists();
                            }
                        }
                        Err(err) => {
                            if err.downcast_ref::<Unauthorized>().is_some() {
                                on_logout();
                            } else {
                                let message = format!("Could not create playlist: {err:#}");
                                notice(Some(&message));
                            }
                        }
                    },
                );
            });
        }
        button
    }

    fn playlist_button(nav: &Rc<Navigator>, name: &str, id: &str) -> Button {
        let label_text = if name.trim().is_empty() {
            "Untitled playlist"
        } else {
            name
        };
        let button = Button::new();
        button.add_css_class("jg-nav-btn");
        button.add_css_class("jg-playlist-btn");
        button.set_halign(gtk4::Align::Fill);
        button.set_tooltip_text(Some(label_text));

        let body = GtkBox::new(Orientation::Horizontal, 13);
        let icon = Image::from_icon_name("media-playlist-consecutive-symbolic");
        icon.add_css_class("jg-nav-icon");
        let text = Label::builder()
            .label(label_text)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .build();
        text.add_css_class("jg-nav-label");
        body.append(&icon);
        body.append(&text);
        button.set_child(Some(&body));

        let nav = nav.clone();
        let route_id = id.to_string();
        let route_name = label_text.to_string();
        button.connect_clicked(move |_| {
            nav.open_root(
                Route::Playlist(PlaylistRef {
                    id: route_id.clone(),
                    name: route_name.clone(),
                }),
                Section::Playlist(route_id.clone()),
            );
        });
        button
    }
}

fn apply_active(
    active: Option<&Section>,
    nav_buttons: &[(Section, Button)],
    playlist_buttons: &[(String, Button)],
) {
    for (candidate, button) in nav_buttons {
        set_button_active(button, active == Some(candidate));
    }
    let active_playlist = match active {
        Some(Section::Playlist(id)) => Some(id.as_str()),
        _ => None,
    };
    for (id, button) in playlist_buttons {
        set_button_active(button, active_playlist == Some(id.as_str()));
    }
}

fn set_button_active(button: &Button, active: bool) {
    if active {
        button.add_css_class("active");
    } else {
        button.remove_css_class("active");
    }
}
