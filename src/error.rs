use axum::{
    Json,
    http::StatusCode,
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

    #[error("Already exists: {0}")]
    AlreadyExists(String),

    #[error("Unsupported database schema version {found} (supported up to {supported})")]
    UnsupportedSchemaVersion { found: i64, supported: i64 },

    #[error("Database corruption detected: {0}")]
    DatabaseCorruption(String),

    #[error("Database unavailable: {0}")]
    DatabaseUnavailable(String),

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

impl EngineError {
    pub fn io_path(path: impl Into<String>, source: std::io::Error) -> Self {
        Self::IoPath {
            path: path.into(),
            source,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidPath(_) | Self::InvalidConfig(_) | Self::InvalidFrontmatter { .. } => {
                "INVALID_INPUT"
            }
            Self::ProjectNotFound(_) | Self::SubprojectNotFound(_) | Self::DocumentNotFound(_) => {
                "NOT_FOUND"
            }
            Self::UnsupportedContentType => "UNSUPPORTED_MEDIA_TYPE",
            Self::ProjectUnhealthy { .. } => "PROJECT_UNHEALTHY",
            Self::AlreadyExists(_) => "ALREADY_EXISTS",
            Self::UnsupportedSchemaVersion { .. } | Self::DatabaseCorruption(_) => {
                "STORAGE_CORRUPTION"
            }
            Self::DatabaseUnavailable(_) => "STORAGE_UNAVAILABLE",
            Self::IoPath { .. } | Self::Io(_) | Self::Database(_) => "INTERNAL_ERROR",
        }
    }

    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::InvalidPath(_) | Self::InvalidConfig(_) | Self::InvalidFrontmatter { .. } => {
                StatusCode::BAD_REQUEST
            }
            Self::ProjectNotFound(_) | Self::SubprojectNotFound(_) | Self::DocumentNotFound(_) => {
                StatusCode::NOT_FOUND
            }
            Self::UnsupportedContentType => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Self::ProjectUnhealthy { .. } | Self::DatabaseUnavailable(_) => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Self::AlreadyExists(_) => StatusCode::CONFLICT,
            Self::UnsupportedSchemaVersion { .. }
            | Self::DatabaseCorruption(_)
            | Self::IoPath { .. }
            | Self::Io(_)
            | Self::Database(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn exit_code(&self) -> i32 {
        match self {
            Self::InvalidPath(_)
            | Self::InvalidConfig(_)
            | Self::InvalidFrontmatter { .. }
            | Self::UnsupportedContentType => 2,
            Self::ProjectNotFound(_) | Self::SubprojectNotFound(_) | Self::DocumentNotFound(_) => 3,
            Self::AlreadyExists(_) => 4,
            Self::ProjectUnhealthy { .. } => 5,
            Self::UnsupportedSchemaVersion { .. }
            | Self::DatabaseCorruption(_)
            | Self::DatabaseUnavailable(_) => 6,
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
}

impl IntoResponse for EngineError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        let body = ApiErrorBody {
            error: ApiErrorDetail {
                code: self.code(),
                message: self.to_string(),
            },
        };
        (status, Json(body)).into_response()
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
}
