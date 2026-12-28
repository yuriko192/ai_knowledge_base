mod api;
mod assets;
mod auth_api;
mod draft_api;
mod guard;
mod history_pages;
mod links;
mod pages;
mod search_api;
mod server;
mod settings_api;
pub mod views;

pub use server::{AppState, build_router, run_server};
