pub mod browse;
pub mod login;
pub mod playback;

use std::future::Future;
use std::sync::OnceLock;

use tokio::runtime::Runtime;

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
