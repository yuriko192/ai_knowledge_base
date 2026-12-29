//! Addresses of Confluence sites and pages.

use base64::{
    Engine as _, alphabet,
    engine::{GeneralPurpose, general_purpose::NO_PAD},
};
use reqwest::Url;

use crate::error::{EngineError, Result};

/// A page address that a user pasted. Only its host decides which profile is asked, so it can never
/// send a request to another server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageUrl {
    pub host: String,
    pub page_id: String,
}

/// `https://acme.atlassian.net` for every way to write the address of a profile.
pub fn site(base_url: &str) -> Option<String> {
    let url = base_url.trim().trim_end_matches('/');
    let url = url.strip_suffix("/wiki").unwrap_or(url);
    let parsed = Url::parse(url).ok()?;
    (parsed.scheme() == "https" && parsed.host_str().is_some()).then(|| url.to_string())
}

pub fn host(address: &str) -> Option<String> {
    let url = Url::parse(address.trim()).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

pub fn is_page_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
}

/// Confluence swaps the two characters of the usual URL-safe alphabet.
fn short_link_id(code: &str) -> Option<String> {
    let mut code = code.replace('_', "+").replace('-', "/");
    // Trailing zero bytes are left out, so a group can be too short to decode.
    while code.len() % 4 == 1 {
        code.push('A');
    }
    let engine = GeneralPurpose::new(
        &alphabet::STANDARD,
        NO_PAD.with_decode_allow_trailing_bits(true),
    );
    let bytes = engine.decode(code).ok()?;
    if bytes.is_empty() || bytes[bytes.len().min(8)..].iter().any(|b| *b != 0) {
        return None;
    }
    let mut id = [0; 8];
    let length = bytes.len().min(8);
    id[..length].copy_from_slice(&bytes[..length]);
    Some(u64::from_le_bytes(id).to_string()).filter(|id| id != "0")
}

pub fn parse_page_url(raw: &str) -> Result<PageUrl> {
    let invalid = |reason: &str| EngineError::InvalidConfig(reason.to_string());
    let raw = raw.trim();
    let url = Url::parse(raw)
        .ok()
        .filter(|url| url.scheme() == "https")
        .ok_or_else(|| invalid("Paste the full address of a page, starting with https://"))?;
    let host = host(raw).ok_or_else(|| invalid("The address has no host"))?;
    let segments: Vec<&str> = url
        .path_segments()
        .map(|segments| segments.filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();

    let page_id = match segments.as_slice() {
        ["wiki", "spaces", _, "pages", "edit-v2" | "edit", id, ..]
        | ["wiki", "spaces", _, "pages", id, ..] => Some((*id).to_string()),
        ["wiki", "pages", "viewpage.action", ..] => url
            .query_pairs()
            .find(|(name, _)| name == "pageId")
            .map(|(_, id)| id.into_owned()),
        ["wiki", "x", code] => short_link_id(code),
        ["wiki", "spaces", _, kind, ..] => {
            let name = match *kind {
                "blog" => "a blog post",
                "whiteboard" => "a whiteboard",
                "database" => "a database",
                "folder" => "a folder",
                "embed" => "an embedded link",
                _ => "not a page",
            };
            return Err(EngineError::InvalidConfig(format!(
                "This address is {name}. Only pages can be used."
            )));
        }
        _ => None,
    };
    page_id
        .filter(|id| is_page_id(id))
        .map(|page_id| PageUrl { host, page_id })
        .ok_or_else(|| invalid("This is not the address of a Confluence page"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_id_is_found_in_every_form_of_an_address() {
        for (path, id) in [
            ("spaces/ENG/pages/123456/Release+Plan", "123456"),
            ("spaces/~7120/pages/123456", "123456"),
            ("spaces/ENG/pages/edit-v2/123456?draftShareId=x", "123456"),
            ("pages/viewpage.action?spaceKey=X&pageId=123456", "123456"),
            // Real pairs from Confluence.
            ("x/QwKRJQE", "4925227587"),
            ("x/2AIOJgE", "4933419736"),
        ] {
            let url = format!(" https://Acme.atlassian.net/wiki/{path} ");
            let page = parse_page_url(&url).unwrap();
            assert_eq!(
                (page.host.as_str(), page.page_id.as_str()),
                ("acme.atlassian.net", id)
            );
        }
    }

    #[test]
    fn the_two_special_characters_of_a_short_link_are_swapped() {
        let id = u64::from_le_bytes([0xfb, 0xff, 0x01, 0, 0, 0, 0, 0]);
        assert_eq!(short_link_id("_-8B"), Some(id.to_string()));
        assert_eq!(short_link_id(""), None);
        assert_eq!(short_link_id("%%"), None);
    }

    #[test]
    fn other_addresses_are_refused() {
        for url in [
            "",
            "acme.atlassian.net/wiki/spaces/ENG/pages/1",
            "http://acme.atlassian.net/wiki/spaces/ENG/pages/1",
            "https://acme.atlassian.net/browse/KEY-1",
            "https://acme.atlassian.net/wiki/spaces/ENG/pages/1x",
            "https://acme.atlassian.net/wiki/spaces/ENG/pages/..%2F..%2Fadmin",
        ] {
            assert!(parse_page_url(url).is_err(), "{url}");
        }
        for (kind, name) in [("blog", "a blog post"), ("whiteboard", "a whiteboard")] {
            let url = format!("https://acme.atlassian.net/wiki/spaces/ENG/{kind}/1");
            let err = parse_page_url(&url).unwrap_err().to_string();
            assert!(err.contains(name), "{err}");
        }
    }

    #[test]
    fn a_profile_can_be_written_in_several_ways() {
        for url in [
            "https://acme.atlassian.net",
            " https://acme.atlassian.net/ ",
            "https://acme.atlassian.net/wiki",
            "https://acme.atlassian.net/wiki/",
        ] {
            assert_eq!(site(url).as_deref(), Some("https://acme.atlassian.net"));
        }
        assert_eq!(site("http://acme.atlassian.net"), None);
        assert_eq!(site("acme"), None);
        assert_eq!(
            host("https://ACME.net:8443/x").as_deref(),
            Some("acme.net:8443")
        );
    }
}
