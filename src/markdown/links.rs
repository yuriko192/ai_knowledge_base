pub(crate) fn percent_decode(input: &str) -> Option<String> {
    let mut bytes = input.bytes();
    let mut out = Vec::with_capacity(input.len());
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            out.push(byte);
            continue;
        }
        let high = char::from(bytes.next()?).to_digit(16)?;
        let low = char::from(bytes.next()?).to_digit(16)?;
        out.push((high * 16 + low) as u8);
    }
    String::from_utf8(out).ok()
}

/// Resolves a link written in `doc_rel_path` into a project-relative target and
/// its trailing `?query` or `#fragment`. Returns `None` for links that do not
/// point to a file inside the project.
pub fn resolve_relative_link<'a>(doc_rel_path: &str, href: &'a str) -> Option<(String, &'a str)> {
    let (path, suffix) = href.split_at(href.find(['?', '#']).unwrap_or(href.len()));
    let has_scheme = path
        .split('/')
        .next()
        .is_some_and(|first| first.contains(':'));
    if path.is_empty() || path.starts_with('/') || has_scheme {
        return None;
    }

    let mut segments: Vec<&str> = doc_rel_path.split('/').collect();
    segments.pop();

    let decoded = percent_decode(path)?;
    for segment in decoded.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            other => segments.push(other),
        }
    }

    Some((segments.join("/"), suffix))
}

#[cfg(test)]
mod tests {
    use super::resolve_relative_link;

    fn resolve(href: &str) -> Option<(String, &str)> {
        resolve_relative_link("phase-1/spec.md", href)
    }

    #[test]
    fn resolves_against_the_document_directory() {
        assert_eq!(resolve("../notes.md"), Some(("notes.md".into(), "")));
        assert_eq!(resolve("./a.md#top"), Some(("phase-1/a.md".into(), "#top")));
        assert_eq!(
            resolve("my%20file.md"),
            Some(("phase-1/my file.md".into(), ""))
        );
    }

    #[test]
    fn ignores_links_outside_the_project() {
        for href in [
            "#top",
            "/health",
            "https://a.dev/x.md",
            "mailto:a@b.dev",
            "../../x.md",
        ] {
            assert_eq!(resolve(href), None, "{href}");
        }
    }
}
