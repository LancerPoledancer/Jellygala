pub mod appearance;
pub mod art;
pub mod background;
pub mod browse;
pub mod components;
pub mod home;
pub mod library;
pub mod login;
pub mod nav;
pub mod playback;
pub mod queue;
pub mod sidebar;
pub mod sigil_slider;
pub mod snapshots;
pub mod turntable;
pub mod window_controls;

use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;
use std::sync::OnceLock;

use tokio::runtime::Runtime;

use crate::playback_controller::PlaybackSnapshot;

/// Callback used to surface errors in the shell's banner.
pub type Notice = Rc<dyn Fn(Option<&str>)>;

/// Re-export the snapshots module's SnapshotBus for use in other modules.
pub use snapshots::SnapshotBus;

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("jellygala-http")
            .enable_all()
            .build()
            .expect("failed to start async runtime")
    })
}

/// Runs `fut` on the Tokio runtime without waiting for a result.
pub fn spawn_background<F>(fut: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    runtime().spawn(fut);
}

/// Runs `fut` on the Tokio runtime and passes its output to `on_done` on the GTK main thread.
pub fn spawn_task<T, F, C>(fut: F, on_done: C)
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
    C: FnOnce(T) + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    runtime().spawn(async move {
        let _ = tx.send(fut.await);
    });
    drop(glib::spawn_future_local(async move {
        if let Ok(result) = rx.await {
            on_done(result);
        }
    }));
}
