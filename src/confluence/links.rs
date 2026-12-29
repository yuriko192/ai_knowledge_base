//! Links of a document and of its page name the same files and pages in different ways. Both
//! directions are exact, so that a link that nobody touched is no change.

use std::collections::BTreeMap;

use super::inline::remote_file;
use crate::{
    attachment::links::{destinations, encode},
    markdown::{cfm::REMOTE_FILE, percent_decode, resolve_relative_link},
};

/// Where a file is in Confluence, for a file that is not saved in the project.
pub fn file_url(site: &str, page_id: &str, filename: &str) -> String {
    let name = remote_file(filename);
    let name = name.strip_prefix(REMOTE_FILE).unwrap_or(&name);
    format!("{site}/wiki/download/attachments/{page_id}/{name}")
}

pub fn page_url(site: &str, space_key: &str, page_id: &str) -> String {
    format!("{site}/wiki/spaces/{space_key}/pages/{page_id}")
}

fn replace(content: &str, new: impl Fn(&str) -> Option<String>) -> String {
    let mut out = content.to_string();
    for (span, _) in destinations(content).into_iter().rev() {
        if let Some(link) = new(&content[span.clone()]) {
            out.replace_range(span, &link);
        }
    }
    out
}

/// The name of the file that a `confluence:` link means.
pub fn remote_name(link: &str) -> Option<String> {
    percent_decode(link.strip_prefix(REMOTE_FILE)?)
}

/// The files that are only in Confluence, in the order of their links.
pub fn remote_names(content: &str) -> Vec<String> {
    let mut names = Vec::new();
    for (span, _) in destinations(content) {
        if let Some(name) = remote_name(&content[span])
            && !names.contains(&name)
        {
            names.push(name);
        }
    }
    names
}

fn relative(from: &str, to: &str) -> String {
    let mut from: Vec<&str> = from.split('/').collect();
    from.pop();
    let to: Vec<&str> = to.split('/').collect();
    let shared = from
        .iter()
        .zip(&to[..to.len() - 1])
        .take_while(|(a, b)| a == b)
        .count();
    let up = from.len() - shared;
    let start = if up == 0 {
        "./".to_string()
    } else {
        "../".repeat(up)
    };
    format!("{start}{}", encode(&to[shared..].join("/")))
}

/// How the files and pages of a snapshot are called in one document.
#[derive(Debug, Default)]
pub struct Names {
    /// The path of the document.
    pub document: String,
    /// The link to each file, by its name in Confluence.
    pub files: BTreeMap<String, String>,
    /// The path of the document that belongs to a page, by the address of the page.
    pub pages: BTreeMap<String, String>,
}

impl Names {
    /// From the page to the document.
    pub fn localize(&self, body: &str) -> String {
        replace(body, |link| {
            if let Some(name) = remote_name(link) {
                return self.files.get(&name).cloned();
            }
            let at = link.find('#').unwrap_or(link.len());
            let target = self.pages.get(&link[..at])?;
            Some(format!(
                "{}{}",
                relative(&self.document, target),
                &link[at..]
            ))
        })
    }

    /// From the document to the page. `assets` has the name in Confluence for each path.
    pub fn remotize(&self, body: &str, assets: &BTreeMap<String, String>) -> String {
        replace(body, |link| {
            if let Some((name, _)) = self.files.iter().find(|(_, file)| *file == link) {
                return Some(remote_file(name));
            }
            let (target, suffix) = resolve_relative_link(&self.document, link)?;
            if let Some(name) = assets.get(&target) {
                return Some(remote_file(name));
            }
            let (url, _) = self.pages.iter().find(|(_, path)| **path == target)?;
            Some(format!("{url}{suffix}"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "https://acme.atlassian.net/wiki/spaces/ENG/pages/7";

    fn names() -> Names {
        Names {
            document: "team/a.md".to_string(),
            files: BTreeMap::from([(
                "a b.png".to_string(),
                "../_assets/a/1-a%20b.png".to_string(),
            )]),
            pages: BTreeMap::from([(PAGE.to_string(), "other/the plan.md".to_string())]),
        }
    }

    #[test]
    fn links_are_the_same_after_both_directions() {
        let remote = format!(
            "![x](confluence:a%20b.png \"see [it]({PAGE})\") and [plan]({PAGE}#Goals), [web](https://example.com)\n\n`[code]({PAGE})`"
        );
        let local = names().localize(&remote);
        assert!(local.contains("![x](../_assets/a/1-a%20b.png"), "{local}");
        assert!(
            local.contains("[plan](../other/the%20plan.md#Goals)"),
            "{local}"
        );
        assert!(local.contains("[web](https://example.com)"), "{local}");
        assert!(local.contains(&format!("`[code]({PAGE})`")), "{local}");
        assert_eq!(names().remotize(&local, &BTreeMap::new()), remote);
    }

    #[test]
    fn a_new_file_gets_its_name_in_confluence() {
        let assets = BTreeMap::from([("_assets/a/new.png".to_string(), "n (1).png".to_string())]);
        assert_eq!(
            names().remotize("![](../_assets/a/new.png)", &assets),
            "![](confluence:n%20%281%29.png)"
        );
        let unknown = "[x](./nowhere.md)";
        assert_eq!(names().remotize(unknown, &assets), unknown);
    }

    #[test]
    fn files_that_are_only_in_confluence_are_listed_once() {
        let text = "---\ntitle: x\n---\n![](confluence:b.png) [f](confluence:a%20b.pdf) ![](confluence:b.png)\n\n`![](confluence:c.png)`";
        assert_eq!(remote_names(text), ["b.png", "a b.pdf"]);
        assert_eq!(
            remote_name("confluence:%C3%A9.png").as_deref(),
            Some("é.png")
        );
        assert_eq!(remote_name("https://example.com"), None);
    }

    #[test]
    fn relative_paths_go_up_and_down() {
        for (from, to, expected) in [
            ("a.md", "b.md", "./b.md"),
            ("x/a.md", "b.md", "../b.md"),
            ("x/a.md", "x/y/b.md", "./y/b.md"),
            ("x/y/a.md", "x/z/b.md", "../z/b.md"),
        ] {
            assert_eq!(relative(from, to), expected);
        }
    }
}
