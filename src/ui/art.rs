use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use gtk4::gdk::Texture;
use gtk4::glib;

use crate::jellyfin::client::Client;
use crate::ui::spawn_task;

type Callback = Box<dyn FnOnce(Option<Texture>)>;

/// A small LRU cache for album art, shared by the album header, the transport,
/// and the queue. Requests for the same image are coalesced.
#[derive(Clone)]
pub struct ArtCache {
    inner: Rc<RefCell<Inner>>,
}

struct Inner {
    textures: HashMap<String, Texture>,
    order: VecDeque<String>,
    pending: HashMap<String, Vec<Callback>>,
    capacity: usize,
}

impl ArtCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Rc::new(RefCell::new(Inner {
                textures: HashMap::new(),
                order: VecDeque::new(),
                pending: HashMap::new(),
                capacity,
            })),
        }
    }

    fn key(album_id: &str, size: u32) -> String {
        format!("{album_id}@{size}")
    }

    /// Returns the texture when it is already cached.
    pub fn cached(&self, album_id: &str, size: u32) -> Option<Texture> {
        let key = Self::key(album_id, size);
        let mut inner = self.inner.borrow_mut();
        let texture = inner.textures.get(&key).cloned();
        if texture.is_some() {
            inner.touch(&key);
        }
        texture
    }

    /// Loads album art, calling `on_loaded` on the GTK main thread. Failures
    /// (for example, albums without artwork) are reported as `None`.
    pub fn load<F>(&self, client: &Client, album_id: &str, size: u32, on_loaded: F)
    where
        F: FnOnce(Option<Texture>) + 'static,
    {
        let key = Self::key(album_id, size);
        {
            let mut inner = self.inner.borrow_mut();
            if let Some(texture) = inner.textures.get(&key).cloned() {
                inner.touch(&key);
                drop(inner);
                on_loaded(Some(texture));
                return;
            }
            if let Some(waiters) = inner.pending.get_mut(&key) {
                waiters.push(Box::new(on_loaded));
                return;
            }
            inner.pending.insert(key.clone(), vec![Box::new(on_loaded)]);
        }

        let client = client.clone();
        let album_id = album_id.to_string();
        let inner = self.inner.clone();
        spawn_task(
            async move {
                let path = format!(
                    "/Items/{album_id}/Images/Primary?maxWidth={size}&maxHeight={size}&quality=90"
                );
                client.get_bytes(&path).await
            },
            move |result| {
                let texture = result.ok().and_then(|bytes| {
                    let bytes = glib::Bytes::from_owned(bytes);
                    Texture::from_bytes(&bytes).ok()
                });

                let mut inner = inner.borrow_mut();
                if let Some(texture) = &texture {
                    inner.insert(key.clone(), texture.clone());
                }
                if let Some(waiters) = inner.pending.remove(&key) {
                    for waiter in waiters {
                        waiter(texture.clone());
                    }
                }
            },
        );
    }
}

impl Inner {
    fn touch(&mut self, key: &str) {
        if let Some(position) = self.order.iter().position(|entry| entry == key) {
            self.order.remove(position);
        }
        self.order.push_back(key.to_string());
    }

    fn insert(&mut self, key: String, texture: Texture) {
        if !self.textures.contains_key(&key) {
            self.order.push_back(key.clone());
            while self.order.len() > self.capacity {
                if let Some(oldest) = self.order.pop_front() {
                    self.textures.remove(&oldest);
                }
            }
        } else {
            self.touch(&key);
        }
        self.textures.insert(key, texture);
    }
}
