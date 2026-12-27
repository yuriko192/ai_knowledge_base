mod api;
mod assets;
mod draft_api;
mod history_pages;
mod links;
mod pages;
mod server;
pub mod views;

pub use server::{AppState, build_router, run_server};
