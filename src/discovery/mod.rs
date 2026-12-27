mod discovery;
mod health;
mod reconcile;
mod recovery;

pub use discovery::{
    DiscoveredProject, PathCheck, ProjectHandle, check_subproject_path, discover_all,
    discover_project, discover_with, is_project_dir_name, list_subprojects_from_db,
    sync_subprojects_table, walk_subprojects,
};
pub use health::{
    DiscoveredProjectSummary, HealthIssue, HealthIssueCode, IssueSeverity, ProjectHealth,
    RecoveryAction, SubprojectInfo,
};
pub use reconcile::{ReconcileStats, reconcile_documents, reconcile_with};
pub use recovery::{
    Backup, copy_history, create_database, file_timestamp, init_project_config, read_old_rows,
    reconnect_drafts, remove_created_folders, remove_subproject, restore_subproject,
    save_existing_project_config,
};
