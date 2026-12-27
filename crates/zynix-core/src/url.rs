//! Address-bar / search parsing, search-template validation and URL presentation helpers.

use crate::error::{ZynixError, Result};
use crate::model::InternalRoute;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use std::net::IpAddr;
use url::Url;

/// Default search template. HTTPS-only; users may replace it with any validated HTTPS template.
pub const DEFAULT_SEARCH_TEMPLATE: &str = "https://duckduckgo.com/?q={query}";

/// Placeholder inside a search template URL.
pub const SEARCH_PLACEHOLDER: &str = "{query}";

/// What the address bar should do with its input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressAction {
    /// Open a native `zynix://` page.
    Internal(InternalRoute),
    /// Navigate to a validated URL.
    Navigate(Url),
    /// Run a web search; `url` is fully built from the active HTTPS search template.
    Search { query: String, url: Url },
    /// A magnet/torrent link. Only handled when the user explicitly chooses a Prism action.
    Torrent(String),
}

/// Validate a custom search template.
///
/// Rules:
/// * absolute `https://` URL with a host and no credentials;
/// * contains `{query}` exactly once, in the path or query string (never the host);
/// * no control characters and no fragment placeholder tricks.
pub fn validate_search_template(template: &str) -> Result<String> {
    // Check the raw input first so a trailing newline is not silently trimmed away.
    if template.chars().any(|c| c.is_control()) {
        return Err(ZynixError::InvalidSearchTemplate(
            "template contains control characters".to_string(),
        ));
    }
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return Err(ZynixError::InvalidSearchTemplate(
            "template is empty".to_string(),
        ));
    }
    let parsed = Url::parse(trimmed).map_err(|e| {
        ZynixError::InvalidSearchTemplate(format!("not an absolute URL: {e}"))
    })?;
    if parsed.scheme() != "https" {
        return Err(ZynixError::InvalidSearchTemplate(format!(
            "only https:// templates are allowed (got {})",
            parsed.scheme()
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ZynixError::InvalidSearchTemplate(
            "credentials are not allowed in a search template".to_string(),
        ));
    }
    if parsed.host_str().map(|h| h.is_empty()).unwrap_or(true) {
        return Err(ZynixError::InvalidSearchTemplate(
            "template must include a host".to_string(),
        ));
    }
    let count = trimmed.matches(SEARCH_PLACEHOLDER).count();
    if count != 1 {
        return Err(ZynixError::InvalidSearchTemplate(format!(
            "template must contain {SEARCH_PLACEHOLDER} exactly once (found {count})"
        )));
    }
    // The placeholder must not appear in the authority (host/port/credentials).
    let after_scheme = &trimmed["https://".len()..];
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    if after_scheme[..authority_end].contains(SEARCH_PLACEHOLDER) {
        return Err(ZynixError::InvalidSearchTemplate(
            "placeholder must be in the path or query, not the host".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

/// Build the search URL for `query` from an already validated template. The template is
/// re-validated defensively so a corrupted settings value can never redirect a search to HTTP.
pub fn build_search_url(template: &str, query: &str) -> Result<Url> {
    let template = validate_search_template(template)?;
    let encoded = utf8_percent_encode(query.trim(), NON_ALPHANUMERIC).to_string();
    let filled = template.replace(SEARCH_PLACEHOLDER, &encoded);
    Url::parse(&filled)
        .map_err(|e| ZynixError::InvalidSearchTemplate(format!("built URL is invalid: {e}")))
}

/// True when a scheme-less host should be tried over HTTP: `localhost`/`.localhost` names and
/// raw IPv4/IPv6 literals (routers, dev servers, LAN appliances rarely serve HTTPS on the bare
/// address). Normal DNS names prefer HTTPS.
fn prefers_http(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") {
        return true;
    }
    lower.trim_matches(['[', ']']).parse::<IpAddr>().is_ok()
}

/// Schemes that look like URLs but must never be navigated from the address bar. Anything with
/// `scheme://` is rejected separately; this list covers opaque (`scheme:...`) forms too.
const BLOCKED_SCHEMES: &[&str] = &[
    "javascript",
    "data",
    "vbscript",
    "file",
    "about",
    "blob",
    "chrome",
    "chrome-extension",
    "edge",
    "moz-extension",
    "view-source",
    "mailto",
    "tel",
    "ftp",
    "ftps",
    "ws",
    "wss",
    "jar",
    "resource",
    "ms-msdt",
    "search-ms",
    "shell",
    "res",
    "wyciwyg",
];

/// Validate a host name typed without a scheme. Returns true for DNS names such as
/// `example.com`, IPv4/IPv6 literals, `localhost` and `localhost:3000`.
fn looks_like_host(candidate: &str) -> bool {
    if candidate.is_empty() || candidate.len() > 253 {
        return false;
    }
    if candidate.contains(char::is_whitespace) {
        return false;
    }
    // Split off port.
    let mut bracketed_ipv6 = false;
    let (host, port) = if let Some(stripped) = candidate.strip_prefix('[') {
        // IPv6 literal: [::1]:8080
        let Some(end) = stripped.find(']') else {
            return false;
        };
        let host = &stripped[..end];
        let rest = &stripped[end + 1..];
        let port = if rest.is_empty() {
            None
        } else if let Some(p) = rest.strip_prefix(':') {
            Some(p)
        } else {
            return false;
        };
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        bracketed_ipv6 = true;
        (host, port)
    } else {
        let (host, port) = match candidate.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') => (h, Some(p)),
            Some(_) => return false, // bare IPv6 without brackets is treated as search text
            None => (candidate, None),
        };
        (host, port)
    };
    if let Some(p) = port {
        if p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        if p.parse::<u16>().map(|v| v == 0).unwrap_or(true) {
            return false;
        }
    }
    if bracketed_ipv6 {
        return true;
    }
    let host = host.trim_end_matches('.');
    if host.is_empty() {
        return false;
    }
    if host.eq_ignore_ascii_case("localhost") {
        // A bare "localhost" is far more often a search for the word; "localhost:3000" (with an
        // explicit port) is navigated as a local dev server.
        return port.is_some();
    }
    if host.parse::<std::net::Ipv4Addr>().is_ok() {
        return true;
    }
    // DNS name: labels of [a-z0-9-], not starting/ending with '-', at least one dot, and a TLD
    // of at least two ASCII letters or a punycode label.
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    for label in &labels {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        if label.starts_with('-') || label.ends_with('-') {
            return false;
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return false;
        }
    }
    let tld = labels[labels.len() - 1];
    (tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic()))
        || tld.to_ascii_lowercase().starts_with("xn--")
}

/// Parse address-bar input into an action. Valid URLs navigate; everything else is searched
/// through the HTTPS search template. Dangerous schemes are never navigated.
pub fn parse_address_input(input: &str, search_template: &str) -> Result<AddressAction> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ZynixError::InvalidUrl("address bar input is empty".into()));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(ZynixError::InvalidUrl(
            "address bar input contains control characters".into(),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();

    if lower.starts_with("zynix://") {
        return InternalRoute::parse(trimmed)
            .map(AddressAction::Internal)
            .ok_or_else(|| ZynixError::InvalidUrl(format!("unknown internal page: {trimmed}")));
    }

    if lower.starts_with("magnet:") {
        if lower.contains("xt=urn:btih:") || lower.contains("xt=urn:btmh:") {
            return Ok(AddressAction::Torrent(trimmed.to_string()));
        }
        return Err(ZynixError::InvalidUrl(
            "magnet link is missing an info-hash (xt=urn:btih:...)".into(),
        ));
    }

    if let Some((scheme, _)) = trimmed.split_once(':') {
        let scheme_lower = scheme.to_ascii_lowercase();
        if scheme_lower == "http" || scheme_lower == "https" {
            if trimmed[scheme.len()..].starts_with("://") {
                let url = Url::parse(trimmed)
                    .map_err(|e| ZynixError::InvalidUrl(format!("invalid URL: {e}")))?;
                if url.host_str().map(|h| h.is_empty()).unwrap_or(true) {
                    return Err(ZynixError::InvalidUrl("URL has no host".into()));
                }
                return Ok(AddressAction::Navigate(url));
            }
        } else {
            // Other explicit `scheme://` URLs and opaque dangerous schemes must never be
            // navigated from the address bar. `host:port/path` input is handled below.
            let explicit_authority = trimmed[scheme.len()..].starts_with("://");
            let blocked_opaque = BLOCKED_SCHEMES.contains(&scheme_lower.as_str());
            if explicit_authority || blocked_opaque {
                if scheme
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.')
                {
                    return Err(ZynixError::InvalidUrl(format!(
                        "unsupported URL scheme: {scheme}"
                    )));
                }
            }
        }
    }

    if !trimmed.contains(char::is_whitespace)
        && !trimmed.contains('@')
        && !trimmed.starts_with(['/', '\\'])
    {
        // scheme-less host[:port][/path][?query][#fragment]
        let authority_end = trimmed.find(['/', '?', '#']).unwrap_or(trimmed.len());
        let authority = &trimmed[..authority_end];
        if looks_like_host(authority) {
            // Strip a valid :port before deciding which scheme to try first.
            let host_only = if let Some(stripped) = authority.strip_prefix('[') {
                stripped
                    .find(']')
                    .map(|end| &stripped[..end])
                    .unwrap_or(authority)
            } else {
                match authority.rsplit_once(':') {
                    Some((h, p))
                        if !h.contains(':')
                            && !p.is_empty()
                            && p.bytes().all(|b| b.is_ascii_digit()) =>
                    {
                        h
                    }
                    _ => authority,
                }
            };
            let scheme = if prefers_http(host_only) { "http" } else { "https" };
            let candidate = format!("{scheme}://{trimmed}");
            if let Ok(url) = Url::parse(&candidate) {
                if url.host_str().is_some() {
                    return Ok(AddressAction::Navigate(url));
                }
            }
        }
    }

    let url = build_search_url(search_template, trimmed)?;
    Ok(AddressAction::Search {
        query: trimmed.to_string(),
        url,
    })
}

/// Text shown in the unfocused address bar.
///
/// While editing, the full URL is always shown. When unfocused and `hide_https` is enabled, the
/// `https://` prefix (and a bare trailing slash) is hidden for ordinary HTTPS URLs. `http://`,
/// certificate errors and `zynix://` pages always stay fully visible.
pub fn display_url(url: &str, editing: bool, hide_https: bool) -> String {
    if editing || !hide_https {
        return url.to_string();
    }
    if InternalRoute::parse(url).is_some() {
        return url.to_string();
    }
    let Ok(parsed) = Url::parse(url) else {
        return url.to_string();
    };
    if parsed.scheme() != "https" {
        return url.to_string();
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return url.to_string();
    };
    let trimmed = if parsed.path() == "/" && parsed.query().is_none() && parsed.fragment().is_none()
    {
        rest.trim_end_matches('/')
    } else {
        rest
    };
    trimmed.to_string()
}

/// Whole-site key for shield exceptions, using the embedded public-suffix resolver from
/// adblock-rust so `www.example.co.uk` and `cdn.example.co.uk` share `example.co.uk`.
pub fn site_key(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if let Some(adblock_url) = adblock::url_parser::parse_url(url) {
        let domain = adblock_url.domain().trim_start_matches('.').to_ascii_lowercase();
        if !domain.is_empty() {
            return Some(domain);
        }
        let hostname = adblock_url.hostname().to_ascii_lowercase();
        if !hostname.is_empty() {
            return Some(hostname);
        }
    }
    Some(host.trim_start_matches("www.").to_string())
}

/// Finalize a display title for a tab whose page provided none.
pub fn fallback_title(url: &str) -> String {
    if let Some(route) = InternalRoute::parse(url) {
        return route.title().to_string();
    }
    Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_string()))
        .unwrap_or_else(|| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_routes_parse() {
        assert_eq!(InternalRoute::parse("zynix://newtab"), Some(InternalRoute::NewTab));
        assert_eq!(InternalRoute::parse("ZYNIX://Settings/"), Some(InternalRoute::Settings));
        assert_eq!(InternalRoute::parse("zynix://history"), Some(InternalRoute::History));
        assert_eq!(InternalRoute::parse("zynix://downloads"), Some(InternalRoute::Downloads));
        assert_eq!(InternalRoute::parse("zynix://bookmarks"), Some(InternalRoute::Bookmarks));
        assert_eq!(InternalRoute::parse("zynix://newtab?x=1"), None);
        assert_eq!(InternalRoute::parse("zynix://unknown"), None);
        assert_eq!(InternalRoute::parse("https://newtab"), None);
        for route in InternalRoute::ALL {
            assert_eq!(InternalRoute::parse(route.url()), Some(route));
        }
    }

    #[test]
    fn valid_search_templates_are_accepted() {
        assert!(validate_search_template("https://duckduckgo.com/?q={query}").is_ok());
        assert!(validate_search_template("https://search.example.org/find/{query}/all").is_ok());
        assert!(validate_search_template("https://www.startpage.com/sp/search?query={query}&lang=en").is_ok());
        assert_eq!(
            validate_search_template("  https://example.com/?q={query}  ").unwrap(),
            "https://example.com/?q={query}"
        );
    }

    #[test]
    fn http_and_non_http_search_templates_are_rejected() {
        for bad in [
            "http://example.com/?q={query}",
            "http://duckduckgo.com/?q={query}",
            "javascript:alert({query})",
            "file:///c:/{query}",
            "ftp://example.com/?q={query}",
            "data:text/html,{query}",
            "example.com/?q={query}",
            "",
        ] {
            let err = validate_search_template(bad).unwrap_err();
            assert!(matches!(err, ZynixError::InvalidSearchTemplate(_)), "{bad} => {err:?}");
        }
    }

    #[test]
    fn search_template_requires_placeholder_once_and_in_safe_position() {
        for bad in [
            "https://example.com/search",
            "https://example.com/?q={query}&r={query}",
            "https://{query}.example.com/",
            "https://user:{query}@example.com/",
            "https://example.com/?q={query}\n",
        ] {
            assert!(validate_search_template(bad).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn urls_and_searches_are_distinguished() {
        let cases = [
            ("https://example.com/a?b=1", "https://example.com/a?b=1"),
            ("http://example.com/", "http://example.com/"),
            ("example.com", "https://example.com/"),
            ("example.com/path?x=1#frag", "https://example.com/path?x=1#frag"),
            ("sub.example.co.uk:8443/a", "https://sub.example.co.uk:8443/a"),
            ("localhost:3000/api", "http://localhost:3000/api"),
            ("127.0.0.1:8080", "http://127.0.0.1:8080/"),
            ("192.168.1.20", "http://192.168.1.20/"),
            ("8.8.8.8", "http://8.8.8.8/"),
            ("[::1]:5173", "http://[::1]:5173/"),
        ];
        for (input, expected) in cases {
            match parse_address_input(input, DEFAULT_SEARCH_TEMPLATE).unwrap() {
                AddressAction::Navigate(u) => assert_eq!(u.as_str(), expected, "input={input}"),
                other => panic!("expected Navigate for {input}, got {other:?}"),
            }
        }
    }

    #[test]
    fn plain_text_is_searched_with_encoded_query() {
        let template = "https://search.example/?q={query}";
        for (input, query) in [
            ("rust browser", "rust browser"),
            ("  hello world  ", "hello world"),
            ("what is 2+2?", "what is 2+2?"),
            ("music", "music"),
            ("example", "example"),
            ("note: buy milk", "note: buy milk"),
            ("foo@bar.com", "foo@bar.com"),
            ("C:\\Users\\me\\file.txt", "C:\\Users\\me\\file.txt"),
            ("localhost", "localhost"),
        ] {
            match parse_address_input(input, template).unwrap() {
                AddressAction::Search { query: q, url } => {
                    assert_eq!(q, query, "input={input}");
                    assert_eq!(url.scheme(), "https");
                    assert_eq!(url.host_str(), Some("search.example"));
                    assert!(!url.as_str().contains(' '), "query must be encoded: {url}");
                }
                other => panic!("expected Search for {input}, got {other:?}"),
            }
        }
        let url = build_search_url(template, "a&b=c d").unwrap();
        assert!(url.as_str().contains("a%26b%3Dc%20d"), "{url}");
    }

    #[test]
    fn empty_input_and_dangerous_schemes_are_rejected() {
        assert!(parse_address_input("   ", DEFAULT_SEARCH_TEMPLATE).is_err());
        for bad in [
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "file:///C:/Windows/win.ini",
            "vbscript:msgbox(1)",
            "chrome://settings",
            "edge://flags",
            "zynix://nope",
        ] {
            let err = parse_address_input(bad, DEFAULT_SEARCH_TEMPLATE).unwrap_err();
            assert!(matches!(err, ZynixError::InvalidUrl(_)), "{bad} => {err:?}");
        }
    }

    #[test]
    fn internal_and_magnet_inputs_are_classified() {
        assert_eq!(
            parse_address_input("zynix://settings", DEFAULT_SEARCH_TEMPLATE).unwrap(),
            AddressAction::Internal(InternalRoute::Settings)
        );
        let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=test";
        assert_eq!(
            parse_address_input(magnet, DEFAULT_SEARCH_TEMPLATE).unwrap(),
            AddressAction::Torrent(magnet.to_string())
        );
        assert!(parse_address_input("magnet:?dn=no-hash", DEFAULT_SEARCH_TEMPLATE).is_err());
    }

    #[test]
    fn display_url_hides_only_https_prefix_when_requested() {
        assert_eq!(
            display_url("https://example.com/path?q=1", false, true),
            "example.com/path?q=1"
        );
        assert_eq!(display_url("https://example.com/", false, true), "example.com");
        assert_eq!(display_url("https://example.com/", true, true), "https://example.com/");
        assert_eq!(display_url("http://example.com/", false, true), "http://example.com/");
        assert_eq!(display_url("https://example.com/", false, false), "https://example.com/");
        assert_eq!(display_url("zynix://settings", false, true), "zynix://settings");
        assert_eq!(display_url("not a url", false, true), "not a url");
    }

    #[test]
    fn site_key_uses_registrable_domain() {
        assert_eq!(site_key("https://www.example.com/a").as_deref(), Some("example.com"));
        assert_eq!(site_key("https://cdn.news.example.co.uk/x").as_deref(), Some("example.co.uk"));
        assert_eq!(site_key("https://a.b.example.org:8443/").as_deref(), Some("example.org"));
        assert_eq!(site_key("zynix://settings"), None);
        assert_eq!(site_key("file:///tmp/x"), None);
    }
}
