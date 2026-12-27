use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectHealth {
    Healthy,
    Warning,
    Error,
}

impl ProjectHealth {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueSeverity {
    Warning,
    Error,
}

impl IssueSeverity {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthIssueCode {
    MissingProjectConfig,
    InvalidProjectConfig,
    CorruptedDatabase,
    DatabaseUnavailable,
    UnknownConfluenceProfile,
    MissingSubprojectPath,
}

impl HealthIssueCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MissingProjectConfig => "missing_project_config",
            Self::InvalidProjectConfig => "invalid_project_config",
            Self::CorruptedDatabase => "corrupted_database",
            Self::DatabaseUnavailable => "database_unavailable",
            Self::UnknownConfluenceProfile => "unknown_confluence_profile",
            Self::MissingSubprojectPath => "missing_subproject_path",
        }
    }
}

/// A repair that the app can run for an issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum RecoveryAction {
    InitProjectConfig,
    RebuildProjectDb,
    RestoreSubproject { relative_path: String },
    RemoveSubproject { relative_path: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct HealthIssue {
    pub code: HealthIssueCode,
    pub severity: IssueSeverity,
    pub target_path: String,
    pub message: String,
    /// Only for `DatabaseUnavailable`, which has no action.
    pub hint: Option<String>,
    /// Empty when the app cannot fix the problem.
    pub actions: Vec<RecoveryAction>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SubprojectInfo {
    pub id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub relative_path: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscoveredProjectSummary {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub health: ProjectHealth,
    pub document_count: usize,
    pub subprojects: Vec<SubprojectInfo>,
    /// Paths listed in `_index.md`, in file order.
    pub order: Vec<String>,
    pub issues: Vec<HealthIssue>,
}
