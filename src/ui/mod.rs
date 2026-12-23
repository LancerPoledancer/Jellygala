pub mod art;
pub mod background;
pub mod browse;
pub mod components;
pub mod discover;
pub mod home;
pub mod library;
pub mod likes;
pub mod login;
pub mod lyrics;
pub mod marquee;
pub mod nav;
pub mod offline;
pub mod playback;
pub mod queue;
pub mod record_label;
pub mod requests;
pub mod settings;
pub mod sidebar;
pub mod sigil_slider;
pub mod snapshots;
pub mod sorting;
pub mod track_menu;
pub mod turntable;
pub mod window_controls;

use std::future::Future;
use std::sync::OnceLock;

use gtk4::prelude::*;
use tokio::runtime::Runtime;

/// Callback used to surface errors in the shell's banner.
pub use jellygala_core::Notice;

/// Re-export the snapshots module's SnapshotBus for use in other modules.
pub use snapshots::SnapshotBus;

/// Whether the widget sits on a light surface, inferred from the inherited CSS
/// text colour (dark text implies a light surface). Custom-drawn widgets can
/// only read `color` from the stylesheet, so this is how they adapt to a skin.
pub fn prefers_light(widget: &gtk4::Widget) -> bool {
    let color = widget.color();
    let luminance = 0.2126 * f64::from(color.red())
        + 0.7152 * f64::from(color.green())
        + 0.0722 * f64::from(color.blue());
    luminance < 0.5
}

/// Adds one keyboard accelerator to a shortcut controller.
pub fn add_shortcut(
    controller: &gtk4::ShortcutController,
    accelerator: &str,
    action: impl Fn() + 'static,
) {
    let Some(trigger) = gtk4::ShortcutTrigger::parse_string(accelerator) else {
        eprintln!("warning: unknown keyboard shortcut `{accelerator}`");
        return;
    };
    let action = gtk4::CallbackAction::new(move |_, _| {
        action();
        glib::Propagation::Stop
    });
    controller.add_shortcut(gtk4::Shortcut::new(Some(trigger), Some(action)));
}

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

/// Opens the downloads folder in the user's file manager.
pub fn open_downloads_folder(downloads: &crate::downloads::Downloads) {
    let path = downloads.root();
    if let Err(err) = std::fs::create_dir_all(path) {
        downloads.notify(Some(&format!("Could not create {}: {err}", path.display())));
        return;
    }
    let uri = gtk4::gio::File::for_path(path).uri();
    if let Err(err) =
        gtk4::gio::AppInfo::launch_default_for_uri(&uri, None::<&gtk4::gio::AppLaunchContext>)
    {
        downloads.notify(Some(&format!("Could not open the downloads folder: {err}")));
    }
}
