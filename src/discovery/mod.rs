mod discovery;
mod health;
mod reconcile;

pub use discovery::{
    DiscoveredProject, ProjectHandle, discover_all, discover_project, list_subprojects_from_db,
    sync_subprojects_table, walk_subprojects,
};
pub use health::{
    DiscoveredProjectSummary, HealthIssue, HealthIssueCode, IssueSeverity, ProjectHealth,
    SubprojectInfo,
};
pub use reconcile::{ReconcileStats, reconcile_documents};
