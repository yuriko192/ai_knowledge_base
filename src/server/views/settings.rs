use maud::{Markup, html};

use crate::{
    config::McpAccess,
    engine::{Credentials, IndexStatus, ProfileView},
    server::views::search::render_status,
};

fn field(id: &str, label: &str, kind: &str, autocomplete: &str, required: bool) -> Markup {
    html! {
        div class="form-field" {
            label for=(id) { (label) }
            input id=(id) name=(id) type=(kind) autocomplete=(autocomplete) required[required];
        }
    }
}

fn profile_row(profile: &ProfileView) -> Markup {
    let state = match profile.credentials {
        Credentials::Saved => "Saved",
        Credentials::Missing => "Missing",
        Credentials::Unreadable => "Unreadable, enter them again",
    };
    html! {
        tr {
            td { (profile.name) }
            td {
                (profile.base_url)
                @if profile.insecure {
                    " " span class="badge badge-warning" { "not https" }
                }
            }
            td { (profile.email.as_deref().unwrap_or_default()) }
            td { (state) }
            td {
                button
                    type="button"
                    class="btn btn-sm"
                    data-profile-edit=(profile.name)
                    data-base-url=(profile.base_url)
                    data-email=(profile.email.as_deref().unwrap_or_default())
                { "Edit" }
                " "
                button type="button" class="btn btn-sm" data-profile-test=(profile.name) { "Test Connection" }
                " "
                button type="button" class="btn btn-sm btn-danger" data-profile-delete=(profile.name) {
                    "Delete"
                }
            }
        }
    }
}

/// How an agent reaches the server.
pub struct AgentAccess {
    pub url: String,
    pub access: McpAccess,
}

fn render_agents(agents: &AgentAccess) -> Markup {
    let who = match agents.access {
        McpAccess::Local => "This computer only",
        McpAccess::Network => "Everyone in the network",
    };
    html! {
        section class="card settings-card" {
            h2 { "Agents (MCP)" }
            p { "Address: " code class="mono" { (agents.url) } }
            p { "Who can connect: " strong { (who) } }
            small {
                "To change this, set " code { "server.mcp_access" } " to " code { "local" }
                " or " code { "network" } " in " code { "config.yaml" } "."
            }
            p { "Connect Claude Code:" }
            pre { code { "claude mcp add --transport http cowrite " (agents.url) } }
        }
    }
}

pub fn render_settings(
    profiles: &[ProfileView],
    ollama_url: &str,
    search: &[IndexStatus],
    agents: &AgentAccess,
) -> Markup {
    html! {
        h1 { "Settings" }
        section class="card settings-card" {
            h2 { "Change Password" }
            form class="form-stack" method="post" data-password-form {
                div class="form-error" data-settings-error role="alert" hidden {}
                p data-password-done hidden { "The password was changed." }
                (field("current_password", "Current password", "password", "current-password", true))
                (field("new_password", "New password", "password", "new-password", true))
                (field("repeat_password", "Repeat new password", "password", "new-password", true))
                button type="submit" class="btn btn-primary" { "Change Password" }
            }
        }
        section class="card settings-card" {
            h2 { "Search" }
            form class="form-stack" method="post" data-ollama-form {
                div class="form-error" data-settings-error role="alert" hidden {}
                div class="form-field" {
                    label for="ollama_url" { "Ollama address" }
                    input id="ollama_url" name="ollama_url" type="url" value=(ollama_url) required;
                }
                small {
                    "The text of documents is sent to this address. Projects with their own \
                     embeddings settings keep their address."
                }
                button type="submit" class="btn btn-primary" { "Save Address" }
            }
            (render_status(search))
        }
        (render_agents(agents))
        section class="card settings-card" {
            h2 { "Confluence Profiles" }
            @if profiles.is_empty() {
                p { "No profiles yet." }
            } @else {
                table class="profile-table" {
                    thead {
                        tr {
                            th { "Name" } th { "Base URL" } th { "Email" } th { "Credentials" } th {}
                        }
                    }
                    tbody {
                        @for profile in profiles {
                            (profile_row(profile))
                        }
                    }
                }
            }
            form class="form-stack" method="post" data-profile-form {
                div class="form-error" data-settings-error role="alert" hidden {}
                p data-profile-done role="status" hidden {}
                input type="hidden" name="previous_name";
                (field("name", "Name", "text", "off", true))
                (field("base_url", "Base URL", "url", "off", true))
                (field("email", "Email", "email", "off", true))
                (field("api_token", "API token", "password", "new-password", false))
                small {
                    "Use an API token without scopes. A token with scopes works only at another address, which is not supported."
                }
                small { "Leave the token empty to keep the saved one while the base URL stays the same. After Edit, a new name renames the profile." }
                button type="submit" class="btn btn-primary" { "Save Profile" }
            }
        }
    }
}
