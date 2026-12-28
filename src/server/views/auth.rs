//! Setup and login, which show no project data.

use maud::{DOCTYPE, Markup, html};

use crate::{auth::vault::MIN_PASSWORD_CHARS, server::views::icons};

fn small_page(title: &str, content: Markup) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (title) " — Cowrite" }
                link rel="icon" type="image/svg+xml" href="/static/logo.svg";
                link rel="stylesheet" href="/static/app.css";
                link rel="stylesheet" href="/static/pages/auth.css";
                script src="/static/pages/login.js" defer {}
            }
            body {
                main class="auth-page card" {
                    h1 { (title) }
                    (content)
                }
            }
        }
    }
}

fn password_field(id: &str, label: &str, autocomplete: &str) -> Markup {
    html! {
        div class="form-field" {
            label for=(id) { (label) }
            div class="password-input" {
                input id=(id) name=(id) type="password" autocomplete=(autocomplete) required;
                button
                    type="button"
                    class="password-reveal"
                    data-reveal-password
                    aria-label="Show password"
                    aria-pressed="false"
                    aria-controls=(id)
                {
                    (icons::eye())
                    (icons::eye_off())
                }
            }
        }
    }
}

pub fn render_setup() -> Markup {
    small_page(
        "Choose a password",
        html! {
            p {
                "The password protects the Web UI and the saved Confluence credentials. It needs at \
                 least " (MIN_PASSWORD_CHARS) " characters and cannot be recovered."
            }
            form class="form-stack" method="post" data-auth-form="setup" {
                div class="form-error" data-auth-error role="alert" hidden {}
                (password_field("password", "Password", "new-password"))
                (password_field("repeat", "Repeat password", "new-password"))
                button type="submit" class="btn btn-primary" { "Set password" }
            }
        },
    )
}

/// `next` is where the browser goes after the login.
pub fn render_login(next: &str) -> Markup {
    small_page(
        "Log in",
        html! {
            form class="form-stack" method="post" data-auth-form="login" data-next=(next) {
                div class="form-error" data-auth-error role="alert" hidden {}
                (password_field("password", "Password", "current-password"))
                button type="submit" class="btn btn-primary" { "Log In" }
            }
            details {
                summary { "Forgot the password?" }
                p {
                    "It cannot be recovered. Stop the server, remove the " code { "auth" }
                    " block from " code { "config.yaml" } ", start the server again and choose a new \
                     password. Documents, history and drafts are not affected. The Confluence \
                     credentials have to be entered again."
                }
            }
        },
    )
}

/// Shown above an open page once its session ends, so that unsaved text stays.
pub fn login_dialog() -> Markup {
    html! {
        dialog class="modal-dialog confirm-dialog" data-login-dialog aria-labelledby="login-dialog-title" {
            form method="post" data-login-form {
                div class="modal-header" { h2 id="login-dialog-title" { "Log in" } }
                div class="modal-body" {
                    p { "Your session ended. Log in to continue." }
                    div class="form-error" data-auth-error role="alert" hidden {}
                    p data-login-setup hidden { "No password is set. " a href="/setup" { "Choose one" } "." }
                    (password_field("login-dialog-password", "Password", "current-password"))
                }
                div class="modal-footer" {
                    button type="button" class="btn" data-login-close { "Close" }
                    button type="submit" class="btn btn-primary" { "Log In" }
                }
            }
        }
    }
}

pub fn lock_dialog() -> Markup {
    html! {
        dialog class="modal-dialog confirm-dialog" data-lock-dialog aria-labelledby="lock-dialog-title" {
            form method="dialog" {
                div class="modal-header" { h2 id="lock-dialog-title" { "Lock Vault" } }
                div class="modal-body" {
                    p {
                        "All browsers are logged out, and Confluence sync stops until the next login."
                    }
                }
                div class="modal-footer" {
                    button type="submit" class="btn" value="cancel" { "Cancel" }
                    button type="submit" class="btn btn-danger" value="lock" { "Lock Vault" }
                }
            }
        }
    }
}
