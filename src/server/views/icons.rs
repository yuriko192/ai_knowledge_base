use maud::{Markup, html};

/// An icon with a `label` is announced to screen readers; without one it is decorative and hidden.
fn icon(
    size: u8,
    class: Option<&str>,
    stroke_width: &str,
    label: Option<&str>,
    shapes: Markup,
) -> Markup {
    html! {
        svg
            class=[class]
            width=(size)
            height=(size)
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width=(stroke_width)
            stroke-linecap="round"
            stroke-linejoin="round"
            role=[label.map(|_| "img")]
            aria-label=[label]
            aria-hidden=[label.is_none().then_some("true")]
        {
            (shapes)
        }
    }
}

pub fn eye() -> Markup {
    icon(
        16,
        Some("icon-eye"),
        "2",
        None,
        html! {
            path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7-10-7-10-7z" {}
            circle cx="12" cy="12" r="3" {}
        },
    )
}

pub fn eye_off() -> Markup {
    icon(
        16,
        Some("icon-eye-off"),
        "2",
        None,
        html! {
            path d="M10.6 5.1A10.7 10.7 0 0 1 12 5c6.5 0 10 7 10 7a18 18 0 0 1-2.4 3.3M6.6 6.6C3.7 8.5 2 12 2 12s3.5 7 10 7a10.6 10.6 0 0 0 5.4-1.6M9.9 9.9a3 3 0 0 0 4.2 4.2" {}
            line x1="3" y1="3" x2="21" y2="21" {}
        },
    )
}

pub fn close() -> Markup {
    icon(
        16,
        None,
        "2",
        None,
        html! {
            line x1="18" y1="6" x2="6" y2="18" {}
            line x1="6" y1="6" x2="18" y2="18" {}
        },
    )
}

pub fn document() -> Markup {
    icon(
        16,
        Some("entry-icon"),
        "2",
        Some("Document"),
        html! {
            path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8zM14 2v6h6" {}
        },
    )
}

pub fn folder() -> Markup {
    icon(
        16,
        Some("entry-icon"),
        "2",
        Some("Subproject"),
        html! {
            path d="M4 20h16a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-8l-2-3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2z" {}
        },
    )
}

pub fn plus() -> Markup {
    icon(
        14,
        None,
        "2",
        None,
        html! {
            line x1="12" y1="5" x2="12" y2="19" {}
            line x1="5" y1="12" x2="19" y2="12" {}
        },
    )
}

pub fn rename_pencil() -> Markup {
    icon(
        15,
        None,
        "2",
        None,
        html! {
            path d="M17 3a2.85 2.83 0 1 1 4 4L7.5 20.5 2 22l1.5-5.5Z" {}
            path d="m15 5 4 4" {}
        },
    )
}

pub fn settings() -> Markup {
    icon(
        14,
        None,
        "2",
        None,
        html! {
            circle cx="12" cy="12" r="3" {}
            path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z" {}
        },
    )
}

pub fn sidebar_toggle() -> Markup {
    icon(
        16,
        Some("sidebar-toggle-icon"),
        "2",
        None,
        html! {
            polyline points="15 18 9 12 15 6" {}
        },
    )
}

pub fn toc_toggle() -> Markup {
    icon(
        16,
        Some("toc-toggle-icon"),
        "2",
        None,
        html! {
            polyline points="9 18 15 12 9 6" {}
        },
    )
}

pub fn tree_chevron() -> Markup {
    icon(
        13,
        Some("tree-chevron-icon"),
        "2.2",
        None,
        html! {
            polyline points="6 9 12 15 18 9" {}
        },
    )
}

pub fn history() -> Markup {
    icon(
        16,
        None,
        "2",
        None,
        html! {
            path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8M3 3v5h5M12 7v5l4 2" {}
        },
    )
}

pub fn arrow_left() -> Markup {
    icon(
        18,
        None,
        "2",
        None,
        html! {
            path d="M19 12H5M12 19l-7-7 7-7" {}
        },
    )
}

/// What a commit did to a file: a square with a sign, colored by the kind of change.
pub fn change_kind(kind: &str) -> Markup {
    let sign = match kind {
        "added" => html! { path d="M12 8v8M8 12h8" {} },
        "deleted" => html! { path d="M8 12h8" {} },
        "renamed" => html! { path d="M8 12h8M13 9l3 3-3 3" {} },
        _ => html! { circle cx="12" cy="12" r="3" fill="currentColor" {} },
    };
    icon(
        14,
        Some(&format!("change-icon change-{kind}")),
        "2",
        Some(kind),
        html! {
            rect x="3" y="3" width="18" height="18" rx="3" {}
            (sign)
        },
    )
}
