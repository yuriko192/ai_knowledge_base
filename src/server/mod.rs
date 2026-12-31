mod api;
mod assets;
mod auth_api;
mod confluence_api;
mod confluence_pages;
pub(crate) mod draft_api;
pub(crate) mod guard;
mod history_pages;
pub(crate) mod links;
mod pages;
mod search_api;
mod server;
mod settings_api;
pub mod views;

pub use server::{AppState, build_router, run_server};
