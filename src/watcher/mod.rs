//! Watches the data directory and scans what changed outside the app.

mod events;
mod watcher;

pub use watcher::watch_data_dir;
