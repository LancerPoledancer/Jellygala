//! Navigation state and shared UI context.
//!
//! `Navigator` owns the route history and renders pages into a weak reference
//! to the main content host. Widgets only receive an `Rc<Navigator>` callback
//! handle, while the navigator itself never holds the page widgets strongly,
//! so replacing a page or tearing down the browse view releases everything
//! that belonged to it.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gtk4::prelude::*;
use gtk4::Box as GtkBox;

use crate::jellyfin::api::{Album, Playlist, Track};
use crate::jellyfin::client::{Client, Unauthorized};
use crate::playback_controller::PlaybackController;
use crate::ui::art::ArtCache;
use crate::ui::{home, library, sidebar::Sidebar, Notice, SnapshotBus};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlbumRef {
    pub id: String,
    pub name: String,
    pub artist: String,
    pub year: Option<i32>,
}

impl AlbumRef {
    pub fn from_album(album: &Album) -> Self {
        Self {
            id: album.id.clone(),
            name: album.name.clone(),
            artist: album.artist_name(),
            year: album.production_year,
        }
    }

    pub fn from_track(track: &Track) -> Option<Self> {
        let id = track.album_id.clone()?;
        Some(Self {
            id,
            name: track.album_name(),
            artist: track.artist_name(),
            year: None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaylistRef {
    pub id: String,
    pub name: String,
}

impl PlaylistRef {
    pub fn from_playlist(playlist: &Playlist) -> Self {
        Self {
            id: playlist.id.clone(),
            name: playlist.name.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Home,
    Search,
    RecentlyPlayed,
    LikedSongs,
    LikedAlbums,
    Artists,
    Albums,
    Album(AlbumRef),
    Artist { id: String, name: String },
    Playlist(PlaylistRef),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Section {
    Home,
    Search,
    RecentlyPlayed,
    LikedSongs,
    LikedAlbums,
    Artists,
    Albums,
    Playlist(String),
}

/// Shared, observable search text. The sidebar owns the entry, while the
/// Search page subscribes to changes without re-rendering the route.
pub struct SearchModel {
    text: RefCell<String>,
    listeners: RefCell<Vec<(u64, Rc<dyn Fn(&str)>)>>,
    next_id: Cell<u64>,
}

impl SearchModel {
    pub fn new() -> Self {
        Self {
            text: RefCell::new(String::new()),
            listeners: RefCell::new(Vec::new()),
            next_id: Cell::new(1),
        }
    }

    pub fn text(&self) -> String {
        self.text.borrow().clone()
    }

    pub fn set_text(&self, text: &str) {
        if self.text.borrow().as_str() == text {
            return;
        }
        *self.text.borrow_mut() = text.to_string();
        let listeners = self.listeners.borrow().clone();
        for (_, listener) in listeners {
            listener(text);
        }
    }

    pub fn subscribe<F>(&self, listener: F) -> u64
    where
        F: Fn(&str) + 'static,
    {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        self.listeners
            .borrow_mut()
            .push((id, Rc::new(listener)));
        id
    }

    pub fn unsubscribe(&self, id: u64) {
        self.listeners
            .borrow_mut()
            .retain(|(listener_id, _)| *listener_id != id);
    }
}

impl Default for SearchModel {
    fn default() -> Self {
        Self::new()
    }
}

/// Everything a page or reusable widget needs to talk to the rest of the app.
#[derive(Clone)]
pub struct UiContext {
    pub client: Client,
    pub controller: Rc<PlaybackController>,
    pub bus: SnapshotBus,
    pub art: ArtCache,
    pub notice: Notice,
    pub on_logout: Rc<dyn Fn()>,
    pub nav: Rc<Navigator>,
    pub search: Rc<SearchModel>,
}

impl UiContext {
    pub fn navigate(&self, route: Route) {
        self.nav.push(route);
    }

    pub fn back(&self) {
        self.nav.back();
    }

    pub fn open_root(&self, route: Route, section: Section) {
        self.nav.open_root(route, section);
    }

    /// Schedules a refresh so it happens after the current signal handler
    /// (for example a heart click) has finished unwinding.
    pub fn reload_soon(&self) {
        let nav = self.nav.clone();
        glib::idle_add_local_once(move || nav.refresh());
    }

    pub fn report_load_error(&self, target: &gtk4::Label, prefix: &str, err: &anyhow::Error) -> bool {
        if err.downcast_ref::<Unauthorized>().is_some() {
            (self.on_logout)();
            true
        } else {
            target.set_label(&format!("{prefix}: {err:#}"));
            target.set_visible(true);
            false
        }
    }
}

pub struct Navigator {
    host: RefCell<glib::WeakRef<GtkBox>>,
    sidebar: RefCell<Weak<Sidebar>>,
    history: RefCell<Vec<Route>>,
    section: RefCell<Section>,
    client: Client,
    controller: Rc<PlaybackController>,
    bus: SnapshotBus,
    art: ArtCache,
    notice: Notice,
    on_logout: Rc<dyn Fn()>,
    search: Rc<SearchModel>,
}

impl Navigator {
    pub fn new(
        host: &GtkBox,
        client: Client,
        controller: Rc<PlaybackController>,
        bus: SnapshotBus,
        art: ArtCache,
        notice: Notice,
        on_logout: Rc<dyn Fn()>,
    ) -> Rc<Self> {
        let weak_host = glib::WeakRef::new();
        weak_host.set(Some(host));
        Rc::new(Self {
            host: RefCell::new(weak_host),
            sidebar: RefCell::new(Weak::new()),
            history: RefCell::new(vec![Route::Home]),
            section: RefCell::new(Section::Home),
            client,
            controller,
            bus,
            art,
            notice,
            on_logout,
            search: Rc::new(SearchModel::new()),
        })
    }

    pub fn set_sidebar(&self, sidebar: &Rc<Sidebar>) {
        *self.sidebar.borrow_mut() = Rc::downgrade(sidebar);
    }

    /// Reloads the server playlist listing in the attached sidebar.
    pub fn refresh_playlists(&self) {
        if let Some(sidebar) = self.sidebar.borrow().upgrade() {
            sidebar.load_playlists();
        }
    }

    pub fn can_back(&self) -> bool {
        self.history.borrow().len() > 1
    }

    pub fn search_model(&self) -> Rc<SearchModel> {
        self.search.clone()
    }

    /// Selects a sidebar section from the top level, replacing history.
    pub fn open_root(self: &Rc<Self>, route: Route, section: Section) {
        *self.section.borrow_mut() = section;
        *self.history.borrow_mut() = vec![route];
        self.render();
    }

    /// Pushes a detail page while keeping the current sidebar section active.
    pub fn push(self: &Rc<Self>, route: Route) {
        self.history.borrow_mut().push(route);
        self.render();
    }

    pub fn back(self: &Rc<Self>) {
        let can_pop = self.history.borrow().len() > 1;
        if can_pop {
            self.history.borrow_mut().pop();
            self.render();
        }
    }

    /// Replaces the current page with a freshly built one (refetching data).
    pub fn refresh(self: &Rc<Self>) {
        self.render();
    }

    /// Switches to the Search section without resetting the typed query.
    /// Does nothing if Search is already showing, so typing stays cheap.
    pub fn open_search(self: &Rc<Self>) {
        if *self.section.borrow() == Section::Search
            && matches!(self.history.borrow().last(), Some(Route::Search))
        {
            return;
        }
        *self.section.borrow_mut() = Section::Search;
        *self.history.borrow_mut() = vec![Route::Search];
        self.render();
    }

    fn render(self: &Rc<Self>) {
        let Some(host) = self.host.borrow().upgrade() else {
            return;
        };
        let route = self
            .history
            .borrow()
            .last()
            .cloned()
            .unwrap_or(Route::Home);
        let section = self.section.borrow().clone();

        while let Some(child) = host.first_child() {
            host.remove(&child);
        }

        let ctx = UiContext {
            client: self.client.clone(),
            controller: self.controller.clone(),
            bus: self.bus.clone(),
            art: self.art.clone(),
            notice: self.notice.clone(),
            on_logout: self.on_logout.clone(),
            nav: self.clone(),
            search: self.search.clone(),
        };

        let page: gtk4::Widget = match &route {
            Route::Home => home::build(&ctx).upcast(),
            other => library::build(&ctx, other),
        };
        host.append(&page);

        if let Some(sidebar) = self.sidebar.borrow().upgrade() {
            sidebar.set_active(&section);
        }
    }
}
