//! Netscape bookmark HTML import (the format exported by Chrome, Edge, Firefox and Safari).
//!
//! Supported structure:
//! ```html
//! <DL><p>
//!     <DT><H3 ADD_DATE="...">Folder</H3>
//!     <DL><p>
//!         <DT><A HREF="https://example.com/" ADD_DATE="1700000000">Example</A>
//!     </DL><p>
//! </DL><p>
//! ```
//! Only `http://` and `https://` links are imported. `javascript:`, `data:`, `place:` and other
//! non-web links are skipped.

use crate::error::{Result, ZynixError};
use crate::model::ImportedBookmark;
use regex::Regex;
use std::sync::OnceLock;
use url::Url;

/// Hard cap on the HTML document we are willing to parse (bounded work).
pub const MAX_BOOKMARK_IMPORT_BYTES: usize = 32 * 1024 * 1024;
/// Hard cap on imported entries per file.
pub const MAX_IMPORTED_BOOKMARKS: usize = 100_000;
/// Maximum folder nesting depth that is tracked (deeper folders are flattened to this depth).
const MAX_FOLDER_DEPTH: usize = 32;

fn tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?is)<\s*(/?)\s*(dl|h3|a)\b([^>]*)>").expect("valid tag regex")
    })
}

fn attr_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?is)([a-z_:][-a-z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#)
            .expect("valid attr regex")
    })
}

fn tag_re_any() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<[^>]*>").expect("valid strip regex"))
}

/// Decode the HTML entities commonly found in bookmark exports.
pub fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        let Some(semi) = after.find(';').filter(|s| *s <= 12) else {
            out.push('&');
            rest = &after[1..];
            continue;
        };
        let entity = &after[1..semi];
        let decoded: Option<char> = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => {
                entity[1..].parse::<u32>().ok().and_then(char::from_u32)
            }
            _ => None,
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &after[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &after[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn clean_text(fragment: &str) -> String {
    let stripped = tag_re_any().replace_all(fragment, " ");
    let decoded = decode_html_entities(&stripped);
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_attrs(raw: &str) -> Vec<(String, String)> {
    attr_re()
        .captures_iter(raw)
        .map(|c| {
            let name = c[1].to_ascii_lowercase();
            let value = c
                .get(2)
                .or_else(|| c.get(3))
                .or_else(|| c.get(4))
                .map(|m| m.as_str())
                .unwrap_or("");
            (name, decode_html_entities(value))
        })
        .collect()
}

/// Normalize a bookmark URL. Only `http` and `https` are accepted; the fragment is kept.
fn normalize_bookmark_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if parsed.host_str().map(|h| h.is_empty()).unwrap_or(true) {
        return None;
    }
    Some(parsed.to_string())
}

fn parse_add_date(raw: &str) -> Option<i64> {
    let n = raw.trim().parse::<i64>().ok()?;
    if n <= 0 {
        return None;
    }
    // Most exporters write seconds; a few write milliseconds.
    Some(if n > 100_000_000_000 { n } else { n * 1000 })
}

/// Parse a Netscape bookmark HTML document into bookmarks in document order.
pub fn parse_netscape_bookmarks(html: &str) -> Result<Vec<ImportedBookmark>> {
    if html.len() > MAX_BOOKMARK_IMPORT_BYTES {
        return Err(ZynixError::BookmarkImport(format!(
            "file is larger than the {} byte import limit",
            MAX_BOOKMARK_IMPORT_BYTES
        )));
    }
    let lower = html.to_ascii_lowercase();
    if !lower.contains("<dl") && !lower.contains("<a ") {
        return Err(ZynixError::BookmarkImport(
            "not a Netscape bookmark HTML file (no <DL> or <A> elements found)".into(),
        ));
    }

    let mut folders: Vec<Option<String>> = Vec::new();
    let mut pending_folder: Option<String> = None;
    let mut bookmarks: Vec<ImportedBookmark> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    for caps in tag_re().captures_iter(html) {
        let closing = caps.get(1).map(|m| m.as_str() == "/").unwrap_or(false);
        let tag = caps[2].to_ascii_lowercase();
        let attrs_raw = caps.get(3).map(|m| m.as_str()).unwrap_or("");
        let tag_end = caps.get(0).map(|m| m.end()).unwrap_or(html.len());
        match (tag.as_str(), closing) {
            ("dl", false) => {
                if folders.len() < MAX_FOLDER_DEPTH {
                    folders.push(pending_folder.take());
                } else {
                    folders.push(None);
                    pending_folder = None;
                }
            }
            ("dl", true) => {
                folders.pop();
            }
            ("h3", false) => {
                // Folder title runs until </H3>.
                let rest = &html[tag_end..];
                let end = find_closing_tag(rest, "h3").unwrap_or(rest.len().min(512));
                let name = clean_text(&rest[..end]);
                pending_folder = Some(if name.is_empty() { "Imported".to_string() } else { name });
            }
            ("a", false) => {
                if bookmarks.len() >= MAX_IMPORTED_BOOKMARKS {
                    return Err(ZynixError::BookmarkImport(format!(
                        "file contains more than {MAX_IMPORTED_BOOKMARKS} bookmarks"
                    )));
                }
                let attrs = parse_attrs(attrs_raw);
                let href = attrs
                    .iter()
                    .find(|(k, _)| k == "href")
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default();
                let Some(url) = normalize_bookmark_url(&href) else {
                    continue;
                };
                if !seen.insert(url.clone()) {
                    continue;
                }
                let rest = &html[tag_end..];
                let end = find_closing_tag(rest, "a").unwrap_or(rest.len().min(1024));
                let mut title = clean_text(&rest[..end]);
                if title.is_empty() {
                    title = url.clone();
                }
                let added_at = attrs
                    .iter()
                    .find(|(k, _)| k == "add_date")
                    .and_then(|(_, v)| parse_add_date(v));
                let folder = folders.iter().rev().find_map(|f| f.clone());
                bookmarks.push(ImportedBookmark {
                    title,
                    url,
                    folder,
                    added_at,
                });
                // The anchor body was consumed; skip ahead so nested markup is not re-scanned as
                // separate anchors (anchors cannot legally nest).
            }
            _ => {}
        }
    }

    if bookmarks.is_empty() && !lower.contains("<dl") {
        return Err(ZynixError::BookmarkImport(
            "no bookmark links could be parsed".into(),
        ));
    }
    Ok(bookmarks)
}

/// Find the byte offset of `</tag>` (case-insensitive) in `s`.
fn find_closing_tag(s: &str, tag: &str) -> Option<usize> {
    let lower = s.to_ascii_lowercase();
    let needle = format!("</{tag}");
    lower.find(&needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<!DOCTYPE NETSCAPE-Bookmark-file-1>
<META HTTP-EQUIV="Content-Type" CONTENT="text/html; charset=UTF-8">
<TITLE>Bookmarks</TITLE>
<H1>Bookmarks</H1>
<DL><p>
    <DT><H3 ADD_DATE="1700000000" LAST_MODIFIED="1700000100">Bookmarks Bar</H3>
    <DL><p>
        <DT><A HREF="https://example.com/" ADD_DATE="1700000001" ICON="data:image/png;base64,AAA">Example &amp; Co</A>
        <DT><A HREF="https://rust-lang.org/?a=1&amp;b=2" ADD_DATE="1700000002">Rust &lt;Language&gt;</A>
        <DT><H3>Docs</H3>
        <DL><p>
            <DT><A HREF='https://doc.rust-lang.org/std/'>Standard Library</A>
            <DT><A HREF="javascript:alert(1)">Bad link</A>
            <DT><A HREF="https://example.com/">Duplicate</A>
        </DL><p>
    </DL><p>
    <DT><A HREF="https://outside.example/page" ADD_DATE="1700000003"></A>
</DL><p>
"#;

    #[test]
    fn parses_nested_folders_entities_and_skips_dangerous_or_duplicate_links() {
        let parsed = parse_netscape_bookmarks(SAMPLE).unwrap();
        assert_eq!(parsed.len(), 4, "{parsed:?}");
        assert_eq!(parsed[0].title, "Example & Co");
        assert_eq!(parsed[0].url, "https://example.com/");
        assert_eq!(parsed[0].folder.as_deref(), Some("Bookmarks Bar"));
        assert_eq!(parsed[0].added_at, Some(1_700_000_001_000));
        assert_eq!(parsed[1].url, "https://rust-lang.org/?a=1&b=2");
        assert_eq!(parsed[1].title, "Rust <Language>");
        assert_eq!(parsed[2].title, "Standard Library");
        assert_eq!(parsed[2].folder.as_deref(), Some("Docs"));
        assert_eq!(parsed[2].added_at, None);
        assert_eq!(parsed[3].url, "https://outside.example/page");
        assert_eq!(parsed[3].title, "https://outside.example/page");
        assert_eq!(parsed[3].folder, None);
    }

    #[test]
    fn rejects_non_bookmark_files_and_oversized_input() {
        assert!(matches!(
            parse_netscape_bookmarks("just some text"),
            Err(ZynixError::BookmarkImport(_))
        ));
        assert!(parse_netscape_bookmarks("{\"roots\": {}}").is_err());
        assert!(parse_netscape_bookmarks("").is_err());
    }

    #[test]
    fn empty_but_well_formed_file_yields_no_bookmarks() {
        let parsed = parse_netscape_bookmarks("<!DOCTYPE NETSCAPE-Bookmark-file-1><DL><p></DL><p>").unwrap();
        assert!(parsed.is_empty());
    }

    #[test]
    fn numeric_entities_and_unquoted_attributes_work() {
        let html = r#"<DL><DT><A HREF=https://example.org/x ADD_DATE=1700000000000>&#72;&#x69; &#39;there&#39;</A></DL>"#;
        let parsed = parse_netscape_bookmarks(html).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].url, "https://example.org/x");
        assert_eq!(parsed[0].title, "Hi 'there'");
        assert_eq!(parsed[0].added_at, Some(1_700_000_000_000));
    }

    #[test]
    fn multiline_anchor_titles_are_collapsed() {
        let html = "<DL><DT><A HREF=\"https://example.org/\">\n  Multi\n  Line\n  Title \n</A></DL>";
        let parsed = parse_netscape_bookmarks(html).unwrap();
        assert_eq!(parsed[0].title, "Multi Line Title");
    }
}
