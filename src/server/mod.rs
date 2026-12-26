mod api;
mod assets;
mod pages;
mod server;
pub mod views;

pub use server::{AppState, build_router, run_server};
