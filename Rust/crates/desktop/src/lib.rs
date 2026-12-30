mod host;
mod model;
mod paint;
mod scene;
pub use host::{run, run_with};
pub use model::*;

/// One shared sink for the main window and all owned dialogs.
#[derive(Clone)]
struct Actions(std::sync::Arc<dyn Fn(Action) + Send + Sync>);
impl Actions {
    fn send(&self, action: Action) {
        (self.0)(action);
    }
}
impl From<std::sync::mpsc::Sender<Action>> for Actions {
    fn from(tx: std::sync::mpsc::Sender<Action>) -> Self {
        Self(std::sync::Arc::new(move |action| {
            let _ = tx.send(action);
        }))
    }
}
