//! Errors as text for an agent: status, code, what happened and what to do next.

use crate::{
    engine::BatchError,
    error::{EngineError, StaleReason},
};

#[derive(Debug)]
pub(super) struct ToolError(pub String);

/// What happened, and what to do next.
fn explain(error: &EngineError) -> (String, Option<&'static str>) {
    let mut message = error.to_string();
    let next = match error {
        EngineError::InvalidConfig(reason) => {
            message.clone_from(reason);
            None
        }
        EngineError::StaleVersion { reason, .. } => {
            let (what, next) = match reason {
                StaleReason::DocumentChanged | StaleReason::ProjectChanged => (
                    "The document changed since you read it.",
                    "Read the document again, then retry with the new hash.",
                ),
                StaleReason::DraftChanged => (
                    "Someone is editing this draft.",
                    "Read the draft again before you save it.",
                ),
                StaleReason::LiveChanged => (
                    "The live document was changed outside the app.",
                    "Read the live document, merge its changes into the draft, then save with \
                     base_blob_hash set to the live hash.",
                ),
            };
            message = what.to_string();
            Some(next)
        }
        EngineError::DraftExists(_) => {
            message = message.replace(" Save or discard it first.", "");
            Some("Edit the draft with target \"draft\", or ask the user to save or discard it.")
        }
        EngineError::WriteInProgress => {
            message = "Another change of this document is running.".to_string();
            Some("Try again.")
        }
        EngineError::AlreadyExists(_) => {
            message = message.replace(
                " Click Rescan and try again.",
                " Ask the user to rescan the project.",
            );
            Some("Choose another path, or update the existing document.")
        }
        EngineError::TextNotFound(_) => {
            Some("Read the document again. old_string must match exactly, without line numbers.")
        }
        EngineError::TextNotUnique { .. } => Some("Add more surrounding text, or set replace_all."),
        EngineError::ProjectNotFound(_) => Some("list_projects shows the projects."),
        EngineError::SubprojectNotFound(_) => {
            Some("list_projects shows the subprojects of each project.")
        }
        EngineError::DocumentNotFound(_) => Some("list_documents shows the documents."),
        EngineError::DraftNotFound(_) => Some(
            "read_document with target \"draft\" shows the draft of a document and its draft_id.",
        ),
        EngineError::CommitNotFound(_) => {
            Some("get_project_history and get_document_history show the commits.")
        }
        EngineError::AttachmentNotFound(_) => Some("list_attachments shows the files."),
        EngineError::ProjectUnhealthy { .. }
        | EngineError::UnsupportedSchemaVersion { .. }
        | EngineError::DatabaseCorruption(_)
        | EngineError::BlobIntegrityError(_)
        | EngineError::DatabaseUnavailable(_) => {
            Some("Tell the user. The Web UI shows how to repair it.")
        }
        EngineError::VaultLocked | EngineError::LoginRequired => {
            Some("Ask the user to log in to the Web UI.")
        }
        EngineError::MergeTokenInvalid => Some(
            "It may be expired, used, revoked, or bound to another agent. Send the merge_handle \
             from the first result, or ask the user for a new token.",
        ),
        EngineError::ConfluenceChanged => {
            message = "The page changed again in Confluence.".to_string();
            Some("Ask the user to review it and to create a new merge token.")
        }
        _ => None,
    };
    (message, next)
}

fn render(error: &EngineError, place: &str) -> ToolError {
    let (message, next) = explain(error);
    let stop = if message.ends_with(['.', '!', '?']) {
        ""
    } else {
        "."
    };
    let next = next.map_or_else(String::new, |next| format!(" {next}"));
    ToolError(format!(
        "{} {}: {place}{message}{stop}{next}",
        error.status_code().as_u16(),
        error.code()
    ))
}

impl From<EngineError> for ToolError {
    fn from(error: EngineError) -> Self {
        render(&error, "")
    }
}

impl From<BatchError> for ToolError {
    fn from(failed: BatchError) -> Self {
        let place = failed.change.map_or_else(String::new, |(index, name)| {
            format!("changes[{index}] '{name}': ")
        });
        render(&failed.error, &place)
    }
}

impl ToolError {
    pub(super) fn invalid(reason: impl std::fmt::Display) -> Self {
        Self(format!("400 INVALID_INPUT: {reason}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(error: EngineError) -> String {
        ToolError::from(error).0
    }

    #[test]
    fn a_stale_version_says_what_to_read_but_not_the_hash() {
        for (reason, expected) in [
            (
                StaleReason::DocumentChanged,
                "409 STALE_VERSION: The document changed since you read it. Read the document \
                 again, then retry with the new hash.",
            ),
            (
                StaleReason::DraftChanged,
                "409 STALE_VERSION: Someone is editing this draft. Read the draft again before \
                 you save it.",
            ),
            (
                StaleReason::LiveChanged,
                "409 STALE_VERSION: The live document was changed outside the app. Read the live \
                 document, merge its changes into the draft, then save with base_blob_hash set to \
                 the live hash.",
            ),
        ] {
            assert_eq!(text(EngineError::stale(reason, "secret")), expected);
        }
    }

    #[test]
    fn an_error_has_its_status_code_and_next_step() {
        let name = || "a.md".to_string();
        for (error, start, end) in [
            (
                EngineError::TextNotFound(name()),
                "400 TEXT_NOT_FOUND: ",
                "without line numbers.",
            ),
            (
                EngineError::TextNotUnique {
                    path: name(),
                    count: 3,
                },
                "400 TEXT_NOT_UNIQUE: old_string occurs 3 times in 'a.md'. ",
                "or set replace_all.",
            ),
            (
                EngineError::DraftExists("'a.md' has a draft. Save or discard it first.".into()),
                "409 DRAFT_EXISTS: 'a.md' has a draft. Edit the draft with target \"draft\"",
                "to save or discard it.",
            ),
            (
                EngineError::WriteInProgress,
                "409 WRITE_IN_PROGRESS: ",
                "running. Try again.",
            ),
            (
                EngineError::AlreadyExists(name()),
                "409 ALREADY_EXISTS: ",
                "or update the existing document.",
            ),
            (
                EngineError::ProjectNotFound(name()),
                "404 NOT_FOUND: ",
                "list_projects shows the projects.",
            ),
            (
                EngineError::DocumentNotFound(name()),
                "404 NOT_FOUND: ",
                "list_documents shows the documents.",
            ),
            (
                EngineError::DatabaseCorruption(name()),
                "500 STORAGE_CORRUPTION: ",
                "The Web UI shows how to repair it.",
            ),
            (
                EngineError::InvalidConfig("no reason".into()),
                "400 INVALID_INPUT: no reason.",
                "no reason.",
            ),
        ] {
            let text = text(error);
            assert!(text.starts_with(start), "{text}");
            assert!(text.ends_with(end), "{text}");
        }
    }

    #[test]
    fn an_error_in_a_batch_names_its_change() {
        let failed = BatchError {
            change: Some((3, "billing/api.md".to_string())),
            error: EngineError::stale(StaleReason::DocumentChanged, "x"),
        };
        let text = ToolError::from(failed).0;
        assert!(
            text.starts_with("409 STALE_VERSION: changes[3] 'billing/api.md': The document"),
            "{text}"
        );
    }
}
