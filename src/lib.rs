pub mod attachment;
pub mod auth;
pub mod config;
pub mod confluence;
pub mod db;
pub mod discovery;
pub mod document;
pub mod draft;
pub mod engine;
pub mod error;
pub mod history;
pub mod markdown;
mod mcp;
pub mod ordering;
pub mod path;
pub mod search;
pub mod server;
pub mod trash;
pub mod watcher;

pub use config::{ProjectConfig, RootConfig, SubprojectConfig};
pub use discovery::{
    DiscoveredProjectSummary, HealthIssue, HealthIssueCode, IssueSeverity, ProjectHealth,
    RecoveryAction, SubprojectInfo,
};
pub use document::{DocumentRecord, DocumentWithContent, DocumentWriteResult};
pub use engine::{KnowledgeEngine, RecoveryOutcome};
pub use error::{EngineError, Result};
pub use markdown::{RenderWarning, RenderWarningCode, RenderedMarkdown, render_html};
pub use path::RelPath;
pub use server::{AppState, build_router, run_server};
