use std::path::Path;

use axum::{
    Json,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, EngineError>;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("Invalid path: {0}")]
    InvalidPath(String),

    #[error("Invalid configuration: {0}")]
    InvalidConfig(String),

    #[error("Invalid search: {0}")]
    InvalidSearch(String),

    #[error("Cannot change {field} in frontmatter of '{path}', frontmatter is invalid")]
    InvalidFrontmatter { field: &'static str, path: String },

    #[error(
        "Unsupported content type: expected application/json or application/x-www-form-urlencoded"
    )]
    UnsupportedContentType,

    #[error("Project not found: {0}")]
    ProjectNotFound(String),

    #[error("Subproject not found: {0}")]
    SubprojectNotFound(String),

    #[error("Document not found: {0}")]
    DocumentNotFound(String),

    #[error("Project '{slug}' is unhealthy and locked from loading: {reason}")]
    ProjectUnhealthy { slug: String, reason: String },

    #[error("{message}")]
    StaleVersion {
        reason: StaleReason,
        message: String,
        current_hash: String,
    },

    #[error("old_string does not occur in '{0}'")]
    TextNotFound(String),

    #[error("old_string occurs {count} times in '{path}'")]
    TextNotUnique { path: String, count: usize },

    #[error(
        "Only programs on the computer of the server can connect. To change this, set server.mcp_access to network in config.yaml."
    )]
    McpLocalOnly,

    #[error("Another change of this document is running. Try again.")]
    WriteInProgress,

    #[error("{0}")]
    DraftExists(String),

    #[error("Commit not found: {0}")]
    CommitNotFound(String),

    #[error("Draft not found: {0}")]
    DraftNotFound(String),

    #[error("Attachment not found: {0}")]
    AttachmentNotFound(String),

    #[error("The file is larger than {0} MB")]
    AttachmentTooLarge(u64),

    #[error("{0}")]
    BlobIntegrityError(String),

    #[error("Already exists: {0}")]
    AlreadyExists(String),

    #[error("Log in to continue")]
    LoginRequired,

    #[error("The vault is locked")]
    VaultLocked,

    #[error("Wrong password")]
    WrongPassword,

    #[error("The request signature is invalid")]
    InvalidSignature,

    #[error("The clock of this device differs too much from the server")]
    ClockSkew { server_time: i64 },

    #[error("No password is set")]
    SetupRequired,

    #[error("The profile is used by these projects: {}", .0.join(", "))]
    ProfileInUse(Vec<String>),

    #[error("Confluence rejected the email or API token of the profile '{0}'")]
    ConfluenceAuth(String),

    #[error("The page does not exist in Confluence, or this account may not see it")]
    ConfluenceNotFound,

    #[error("Confluence is not available: {0}")]
    ConfluenceUnavailable(String),

    #[error("Confluence did not accept this: {0}")]
    ConfluenceRejected(String),

    #[error("The page changed in Confluence. Review the changes first.")]
    ConfluenceChanged,

    #[error("The page is already linked to '{0}'")]
    AlreadyLinked(String),

    #[error(
        "The last common version of this document and its page is not known. Choose which one to keep first."
    )]
    NeedsBaseline,

    #[error("The merge token is not valid")]
    MergeTokenInvalid,

    #[error(
        "The draft still has conflicts. Edit the text between the lines that start with <<<<<<< and >>>>>>>, and remove these lines."
    )]
    MergeConflicts,

    #[error("The page in Confluence did not change, so there is nothing to resolve")]
    NotDrifted,

    #[error("Too many wrong passwords. Try again in {retry_after_secs} seconds.")]
    TooManyAttempts { retry_after_secs: u64 },

    #[error("Unsupported database schema version {found} (supported up to {supported})")]
    UnsupportedSchemaVersion { found: i64, supported: i64 },

    #[error("{0}")]
    DatabaseCorruption(String),

    #[error("Database unavailable: {0}")]
    DatabaseUnavailable(String),

    #[error(
        "The rebuild failed: {original}. The old database could not be moved back: {rollback}. It is kept as {backup_path}"
    )]
    RollbackFailed {
        original: String,
        rollback: String,
        /// Relative to the data directory.
        backup_path: String,
    },

    #[error("I/O error at {path}: {source}")]
    IoPath {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Database error: {0}")]
    Database(#[from] rusqlite::Error),
}

/// Why a change was rejected as stale. The Web UI reacts differently to each one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StaleReason {
    DocumentChanged,
    DraftChanged,
    LiveChanged,
    ProjectChanged,
}

impl EngineError {
    pub fn stale(reason: StaleReason, current_hash: impl Into<String>) -> Self {
        let message = match reason {
            StaleReason::DocumentChanged => {
                "The document changed since it was loaded. Reload and try again."
            }
            StaleReason::DraftChanged => "The draft changed while saving. Check it and save again.",
            StaleReason::LiveChanged => {
                "The live document was changed outside the app. Check the note and save again."
            }
            StaleReason::ProjectChanged => {
                "The project changed since the page was loaded. Reload and try again."
            }
        };
        Self::StaleVersion {
            reason,
            message: message.to_string(),
            current_hash: current_hash.into(),
        }
    }

    pub fn io_path(path: impl Into<String>, source: std::io::Error) -> Self {
        Self::IoPath {
            path: path.into(),
            source,
        }
    }

    /// `relative_path` is relative to the data directory.
    pub fn already_exists(relative_path: &str) -> Self {
        let (name, directory) = match relative_path.rsplit_once('/') {
            Some((directory, name)) => (name, format!("the directory '{directory}'")),
            None => (relative_path, "the data directory".to_string()),
        };
        Self::AlreadyExists(format!("'{name}' already exists in {directory}"))
    }

    /// Like `already_exists`, for a path inside the folder of a project.
    pub fn already_exists_in(project_root: &Path, relative_path: &str) -> Self {
        let slug = project_root
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        Self::already_exists(&format!("{slug}/{relative_path}"))
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidPath(_) | Self::InvalidConfig(_) | Self::InvalidFrontmatter { .. } => {
                "INVALID_INPUT"
            }
            Self::InvalidSearch(_) => "INVALID_SEARCH",
            Self::TextNotFound(_) => "TEXT_NOT_FOUND",
            Self::TextNotUnique { .. } => "TEXT_NOT_UNIQUE",
            Self::McpLocalOnly => "MCP_LOCAL_ONLY",
            Self::ProjectNotFound(_)
            | Self::SubprojectNotFound(_)
            | Self::DocumentNotFound(_)
            | Self::CommitNotFound(_)
            | Self::DraftNotFound(_)
            | Self::AttachmentNotFound(_) => "NOT_FOUND",
            Self::StaleVersion { .. } => "STALE_VERSION",
            Self::WriteInProgress => "WRITE_IN_PROGRESS",
            Self::DraftExists(_) => "DRAFT_EXISTS",
            Self::AttachmentTooLarge(_) => "PAYLOAD_TOO_LARGE",
            Self::UnsupportedContentType => "UNSUPPORTED_MEDIA_TYPE",
            Self::ProjectUnhealthy { .. } => "PROJECT_UNHEALTHY",
            Self::AlreadyExists(_) => "ALREADY_EXISTS",
            Self::LoginRequired | Self::VaultLocked => "LOGIN_REQUIRED",
            Self::WrongPassword => "WRONG_PASSWORD",
            Self::InvalidSignature => "INVALID_SIGNATURE",
            Self::ClockSkew { .. } => "CLOCK_SKEW",
            Self::SetupRequired => "SETUP_REQUIRED",
            Self::ProfileInUse(_) => "PROFILE_IN_USE",
            Self::TooManyAttempts { .. } => "TOO_MANY_ATTEMPTS",
            Self::ConfluenceAuth(_) => "CONFLUENCE_AUTH",
            Self::ConfluenceNotFound => "CONFLUENCE_NOT_FOUND",
            Self::ConfluenceUnavailable(_) => "CONFLUENCE_UNAVAILABLE",
            Self::ConfluenceRejected(_) => "CONFLUENCE_REJECTED",
            Self::ConfluenceChanged => "CONFLUENCE_CHANGED",
            Self::AlreadyLinked(_) => "ALREADY_LINKED",
            Self::NeedsBaseline => "NEEDS_BASELINE",
            Self::MergeTokenInvalid => "MERGE_TOKEN_INVALID",
            Self::MergeConflicts => "MERGE_CONFLICTS",
            Self::NotDrifted => "NOT_DRIFTED",
            Self::UnsupportedSchemaVersion { .. }
            | Self::DatabaseCorruption(_)
            | Self::BlobIntegrityError(_) => "STORAGE_CORRUPTION",
            Self::DatabaseUnavailable(_) => "STORAGE_UNAVAILABLE",
            Self::RollbackFailed { .. } => "ROLLBACK_FAILED",
            Self::IoPath { .. } | Self::Io(_) | Self::Database(_) => "INTERNAL_ERROR",
        }
    }

    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::InvalidPath(_) | Self::InvalidConfig(_) | Self::InvalidFrontmatter { .. } => {
                StatusCode::BAD_REQUEST
            }
            Self::InvalidSearch(_) | Self::TextNotFound(_) | Self::TextNotUnique { .. } => {
                StatusCode::BAD_REQUEST
            }
            Self::McpLocalOnly => StatusCode::FORBIDDEN,
            Self::ProjectNotFound(_)
            | Self::SubprojectNotFound(_)
            | Self::DocumentNotFound(_)
            | Self::CommitNotFound(_)
            | Self::DraftNotFound(_)
            | Self::AttachmentNotFound(_) => StatusCode::NOT_FOUND,
            Self::StaleVersion { .. } | Self::WriteInProgress | Self::DraftExists(_) => {
                StatusCode::CONFLICT
            }
            Self::AttachmentTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            Self::UnsupportedContentType => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Self::ProjectUnhealthy { .. } | Self::DatabaseUnavailable(_) => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Self::AlreadyExists(_) | Self::SetupRequired | Self::ProfileInUse(_) => {
                StatusCode::CONFLICT
            }
            Self::LoginRequired | Self::VaultLocked | Self::WrongPassword => {
                StatusCode::UNAUTHORIZED
            }
            Self::InvalidSignature | Self::ClockSkew { .. } => StatusCode::FORBIDDEN,
            Self::TooManyAttempts { .. } => StatusCode::TOO_MANY_REQUESTS,
            // 401 would open the login dialog in the browser.
            Self::ConfluenceAuth(_) | Self::ConfluenceUnavailable(_) => StatusCode::BAD_GATEWAY,
            Self::ConfluenceNotFound => StatusCode::NOT_FOUND,
            Self::ConfluenceRejected(_) => StatusCode::BAD_REQUEST,
            Self::ConfluenceChanged
            | Self::AlreadyLinked(_)
            | Self::MergeConflicts
            | Self::NotDrifted
            | Self::NeedsBaseline => StatusCode::CONFLICT,
            Self::MergeTokenInvalid => StatusCode::FORBIDDEN,
            Self::UnsupportedSchemaVersion { .. }
            | Self::DatabaseCorruption(_)
            | Self::BlobIntegrityError(_)
            | Self::IoPath { .. }
            | Self::Io(_)
            | Self::Database(_)
            | Self::RollbackFailed { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn exit_code(&self) -> i32 {
        match self {
            Self::InvalidPath(_)
            | Self::InvalidConfig(_)
            | Self::InvalidSearch(_)
            | Self::TextNotFound(_)
            | Self::TextNotUnique { .. }
            | Self::InvalidFrontmatter { .. }
            | Self::UnsupportedContentType
            | Self::ConfluenceRejected(_)
            | Self::AttachmentTooLarge(_) => 2,
            Self::ProjectNotFound(_)
            | Self::SubprojectNotFound(_)
            | Self::DocumentNotFound(_)
            | Self::CommitNotFound(_)
            | Self::DraftNotFound(_)
            | Self::ConfluenceNotFound
            | Self::AttachmentNotFound(_) => 3,
            Self::AlreadyExists(_)
            | Self::StaleVersion { .. }
            | Self::WriteInProgress
            | Self::DraftExists(_)
            | Self::SetupRequired
            | Self::ConfluenceChanged
            | Self::AlreadyLinked(_)
            | Self::NeedsBaseline
            | Self::MergeConflicts
            | Self::NotDrifted
            | Self::ProfileInUse(_) => 4,
            Self::LoginRequired
            | Self::VaultLocked
            | Self::WrongPassword
            | Self::InvalidSignature
            | Self::McpLocalOnly
            | Self::ClockSkew { .. }
            | Self::ConfluenceAuth(_)
            | Self::ConfluenceUnavailable(_)
            | Self::MergeTokenInvalid
            | Self::TooManyAttempts { .. } => 1,
            Self::ProjectUnhealthy { .. } => 5,
            Self::UnsupportedSchemaVersion { .. }
            | Self::DatabaseCorruption(_)
            | Self::DatabaseUnavailable(_)
            | Self::BlobIntegrityError(_)
            | Self::RollbackFailed { .. } => 6,
            Self::IoPath { .. } | Self::Io(_) | Self::Database(_) => 1,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ApiErrorBody {
    pub error: ApiErrorDetail,
}

#[derive(Debug, Serialize)]
pub struct ApiErrorDetail {
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

impl IntoResponse for EngineError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        let details = match &self {
            Self::StaleVersion {
                reason,
                current_hash,
                ..
            } => Some(serde_json::json!({ "reason": reason, "current_hash": current_hash })),
            Self::ClockSkew { server_time } => {
                Some(serde_json::json!({ "server_time": server_time }))
            }
            _ => None,
        };
        let retry_after = match &self {
            Self::TooManyAttempts { retry_after_secs } => Some(*retry_after_secs),
            _ => None,
        };
        let body = ApiErrorBody {
            error: ApiErrorDetail {
                code: self.code(),
                message: self.to_string(),
                details,
            },
        };
        let mut response = (status, Json(body)).into_response();
        if let Some(seconds) = retry_after {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, seconds.into());
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_error_maps_to_its_documented_code_and_status() {
        let text = || "x".to_string();
        let io = || std::io::Error::other("x");
        for (err, code, status) in [
            (EngineError::InvalidPath(text()), "INVALID_INPUT", 400),
            (EngineError::InvalidConfig(text()), "INVALID_INPUT", 400),
            (
                EngineError::InvalidFrontmatter {
                    field: "title",
                    path: text(),
                },
                "INVALID_INPUT",
                400,
            ),
            (
                EngineError::UnsupportedContentType,
                "UNSUPPORTED_MEDIA_TYPE",
                415,
            ),
            (EngineError::TextNotFound(text()), "TEXT_NOT_FOUND", 400),
            (
                EngineError::TextNotUnique {
                    path: text(),
                    count: 2,
                },
                "TEXT_NOT_UNIQUE",
                400,
            ),
            (EngineError::McpLocalOnly, "MCP_LOCAL_ONLY", 403),
            (EngineError::ProjectNotFound(text()), "NOT_FOUND", 404),
            (EngineError::SubprojectNotFound(text()), "NOT_FOUND", 404),
            (EngineError::DocumentNotFound(text()), "NOT_FOUND", 404),
            (
                EngineError::ProjectUnhealthy {
                    slug: text(),
                    reason: text(),
                },
                "PROJECT_UNHEALTHY",
                503,
            ),
            (EngineError::AlreadyExists(text()), "ALREADY_EXISTS", 409),
            (EngineError::LoginRequired, "LOGIN_REQUIRED", 401),
            (EngineError::VaultLocked, "LOGIN_REQUIRED", 401),
            (EngineError::WrongPassword, "WRONG_PASSWORD", 401),
            (EngineError::InvalidSignature, "INVALID_SIGNATURE", 403),
            (EngineError::ClockSkew { server_time: 1 }, "CLOCK_SKEW", 403),
            (EngineError::SetupRequired, "SETUP_REQUIRED", 409),
            (
                EngineError::ProfileInUse(vec![text()]),
                "PROFILE_IN_USE",
                409,
            ),
            (
                EngineError::TooManyAttempts {
                    retry_after_secs: 1,
                },
                "TOO_MANY_ATTEMPTS",
                429,
            ),
            (
                EngineError::UnsupportedSchemaVersion {
                    found: 3,
                    supported: 2,
                },
                "STORAGE_CORRUPTION",
                500,
            ),
            (
                EngineError::DatabaseCorruption(text()),
                "STORAGE_CORRUPTION",
                500,
            ),
            (
                EngineError::DatabaseUnavailable(text()),
                "STORAGE_UNAVAILABLE",
                503,
            ),
            (
                EngineError::RollbackFailed {
                    original: text(),
                    rollback: text(),
                    backup_path: text(),
                },
                "ROLLBACK_FAILED",
                500,
            ),
            (EngineError::Io(io()), "INTERNAL_ERROR", 500),
            (EngineError::io_path("x", io()), "INTERNAL_ERROR", 500),
            (
                EngineError::Database(rusqlite::Error::QueryReturnedNoRows),
                "INTERNAL_ERROR",
                500,
            ),
        ] {
            assert_eq!(err.code(), code, "{err}");
            assert_eq!(err.status_code().as_u16(), status, "{err}");
        }
    }

    #[test]
    fn storage_errors_have_their_own_exit_code() {
        let text = || "x".to_string();
        for err in [
            EngineError::DatabaseCorruption(text()),
            EngineError::DatabaseUnavailable(text()),
            EngineError::RollbackFailed {
                original: text(),
                rollback: text(),
                backup_path: text(),
            },
        ] {
            assert_eq!(err.exit_code(), 6, "{err}");
        }
    }

    #[test]
    fn a_taken_name_is_reported_with_its_directory() {
        let root = Path::new("/data/big-project");
        for (err, expected) in [
            (
                EngineError::already_exists("big-project"),
                "Already exists: 'big-project' already exists in the data directory",
            ),
            (
                EngineError::already_exists_in(root, "config.yaml"),
                "Already exists: 'config.yaml' already exists in the directory 'big-project'",
            ),
            (
                EngineError::already_exists_in(root, "billing/invoices"),
                "Already exists: 'invoices' already exists in the directory 'big-project/billing'",
            ),
        ] {
            assert_eq!(err.to_string(), expected);
        }
    }

    #[test]
    fn a_failed_rollback_names_both_errors_and_the_backup() {
        let message = EngineError::RollbackFailed {
            original: "first".to_string(),
            rollback: "second".to_string(),
            backup_path: "p/knowledge.corrupt-1.db".to_string(),
        }
        .to_string();
        for part in ["first", "second", "p/knowledge.corrupt-1.db"] {
            assert!(message.contains(part), "{message}");
        }
    }
}
