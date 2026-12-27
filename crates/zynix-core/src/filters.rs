//! Filter-list management (validation, HTTPS-only fetching with hop checks, caching, update
//! metadata/status) and the adblock-rust backed network + cosmetic content blocker.
//!
//! Security rules enforced here:
//! * Custom list URLs must be `https://`, without embedded credentials, and must point at a
//!   public destination (no loopback/private/link-local/reserved/single-label hosts).
//! * Redirects are followed only when every hop stays HTTPS on a public destination, with a
//!   bounded redirect count. The response URL is re-checked after the body arrives.
//! * Each list is capped at 20 MiB of decoded body and a bounded number of rules.
//! * A failed or invalid update never replaces a previously cached valid list: the old cache
//!   stays active and the list is marked as using the cached copy.

use crate::db::BrowserDb;
use crate::error::FilterError;
use crate::model::{FilterListCache, FilterListDefinition, FilterListState, FilterStatus, now_ms};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::net::IpAddr;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use url::Url;

/// Per-list download cap (20 MiB, measured on the decoded body).
pub const MAX_FILTER_LIST_BYTES: usize = 20 * 1024 * 1024;
/// Per-list rule/parse limit. Lists with more non-comment lines than this are rejected.
pub const MAX_FILTER_RULES_PER_LIST: u32 = 1_000_000;
/// Maximum number of redirects followed while fetching a filter list.
pub const MAX_FILTER_REDIRECTS: usize = 5;
/// Maximum number of configured filter lists (built-in + custom).
pub const MAX_FILTER_LISTS: usize = 64;
/// Request timeout for a filter list fetch.
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);

pub const EASYLIST_URL: &str = "https://easylist.to/easylist/easylist.txt";
pub const EASYPRIVACY_URL: &str = "https://easylist.to/easylist/easyprivacy.txt";
pub const UBLO_ANNOYANCES_URL: &str = "https://ublockorigin.github.io/uAssets/filters/annoyances.txt";

/// The three built-in lists. All are enabled by default and individually toggleable.
pub fn default_filter_lists() -> Vec<FilterListDefinition> {
    vec![
        FilterListDefinition {
            id: "easylist".to_string(),
            name: "EasyList".to_string(),
            url: EASYLIST_URL.to_string(),
            builtin: true,
            enabled: true,
            position: 0,
        },
        FilterListDefinition {
            id: "easyprivacy".to_string(),
            name: "EasyPrivacy".to_string(),
            url: EASYPRIVACY_URL.to_string(),
            builtin: true,
            enabled: true,
            position: 1,
        },
        FilterListDefinition {
            id: "ublock-annoyances".to_string(),
            name: "uBlock Origin Annoyances".to_string(),
            url: UBLO_ANNOYANCES_URL.to_string(),
            builtin: true,
            enabled: true,
            position: 2,
        },
    ]
}

/// True for globally routable unicast addresses. Loopback, private, link-local, CGNAT,
/// documentation, benchmarking, multicast, broadcast and reserved ranges are rejected.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
            {
                return false;
            }
            // 0.0.0.0/8 ("this network"), 100.64/10 (CGNAT), 192.0.0/24 (IETF protocol),
            // 198.18/15 (benchmarking), 240/4 (reserved, includes 255.255.255.255).
            !(o[0] == 0
                || (o[0] == 100 && (o[1] & 0xC0) == 64)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 198 && (o[1] & 0xFE) == 18)
                || o[0] >= 240)
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(mapped));
            }
            let seg = v6.segments();
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                return false;
            }
            let unique_local = (seg[0] & 0xFE00) == 0xFC00;
            let link_local = (seg[0] & 0xFFC0) == 0xFE80;
            let site_local = (seg[0] & 0xFFC0) == 0xFEC0;
            let documentation = seg[0] == 0x2001 && seg[1] == 0x0DB8;
            let discard = seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0;
            !(unique_local || link_local || site_local || documentation || discard)
        }
    }
}

/// Check that a host (and optional port) names a public destination. DNS names are checked
/// syntactically (single-label / `.local` / `.internal` style names are rejected); literal IPs
/// are checked with [`is_public_ip`].
pub fn check_public_https_hop(url: &Url) -> Result<(), FilterError> {
    if url.scheme() != "https" {
        return Err(FilterError::HttpsOnly(url.scheme().to_string()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(FilterError::CredentialsNotAllowed);
    }
    let host = url
        .host_str()
        .ok_or_else(|| FilterError::InvalidList("URL has no host".into()))?;
    let host = host.trim_matches(['[', ']']).trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return Err(FilterError::NonPublicDestination("empty host".into()));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if !is_public_ip(ip) {
            return Err(FilterError::NonPublicDestination(host));
        }
        return Ok(());
    }
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".home.arpa")
        || host.ends_with(".lan")
        || host.ends_with(".localdomain")
    {
        return Err(FilterError::NonPublicDestination(host));
    }
    if !host.contains('.') {
        return Err(FilterError::NonPublicDestination(format!(
            "single-label host {host}"
        )));
    }
    Ok(())
}

/// Validate a filter-list URL at configuration time (HTTPS, no credentials, public host).
pub fn validate_list_url_static(url: &str) -> Result<String, FilterError> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(FilterError::InvalidList(
            "filter list URL must not be empty or contain whitespace".into(),
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|e| FilterError::InvalidList(format!("invalid filter list URL: {e}")))?;
    if parsed.scheme() != "https" {
        return Err(FilterError::HttpsOnly(parsed.scheme().to_string()));
    }
    check_public_https_hop(&parsed)?;
    Ok(parsed.to_string())
}

/// Count filter rules in a list body. Blank lines, `!` comments and `[Adblock...]` header lines
/// do not count as rules.
pub fn count_filter_rules(text: &str) -> u32 {
    let mut count = 0u32;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('!') || line.starts_with('[') {
            continue;
        }
        count = count.saturating_add(1);
    }
    count
}

/// Validate a fetched filter list body before it may replace a cached list.
pub fn validate_filter_text(text: &str) -> Result<u32, FilterError> {
    if text.is_empty() {
        return Err(FilterError::Parse("filter list is empty".into()));
    }
    if text.contains('\0') {
        return Err(FilterError::InvalidContent(
            "filter list contains NUL bytes".into(),
        ));
    }
    let head = text.trim_start().chars().take(256).collect::<String>().to_ascii_lowercase();
    if head.starts_with("<!doctype html") || head.starts_with("<html") {
        return Err(FilterError::Parse(
            "server returned an HTML page instead of a filter list".into(),
        ));
    }
    let rules = count_filter_rules(text);
    if rules > MAX_FILTER_RULES_PER_LIST {
        return Err(FilterError::TooManyRules(format!(
            "{rules} rules exceeds the limit of {MAX_FILTER_RULES_PER_LIST}"
        )));
    }
    if rules == 0 {
        return Err(FilterError::Parse("filter list contains no rules".into()));
    }
    Ok(rules)
}

/// Result of fetching (or conditionally revalidating) one filter list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchedFilter {
    /// `None` when the server answered `304 Not Modified`.
    pub content: Option<String>,
    pub not_modified: bool,
    pub final_url: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub rule_count: u32,
}

fn header_value(resp: &reqwest::Response, name: &str) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Fetch a filter list over HTTPS with per-hop validation, a 20 MiB body cap and cooperative
/// cancellation.
///
/// Every redirect hop is checked against [`check_public_https_hop`] before it is followed, and
/// the redirect count is bounded by [`MAX_FILTER_REDIRECTS`]. The resulting client is
/// HTTPS-only, so downgrade redirects fail even before the hop policy sees them.
pub async fn fetch_filter_list(
    url: &str,
    etag: Option<&str>,
    last_modified: Option<&str>,
    cancel: Option<&CancellationToken>,
) -> Result<FetchedFilter, FilterError> {
    let url = validate_list_url_static(url)?;

    let hop_error: Arc<std::sync::Mutex<Option<FilterError>>> = Arc::new(std::sync::Mutex::new(None));
    let hop_error_policy = hop_error.clone();
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        // `previous()` contains the URLs already visited, including the original one.
        if attempt.previous().len() > MAX_FILTER_REDIRECTS {
            let err = FilterError::TooManyRedirects(MAX_FILTER_REDIRECTS as u32);
            *hop_error_policy.lock().unwrap() = Some(err.clone());
            return attempt.error(err.to_string());
        }
        match check_public_https_hop(attempt.url()) {
            Ok(()) => attempt.follow(),
            Err(err) => {
                *hop_error_policy.lock().unwrap() = Some(err.clone());
                attempt.error(err.to_string())
            }
        }
    });

    let client = reqwest::Client::builder()
        .redirect(policy)
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .timeout(FETCH_TIMEOUT)
        .user_agent(concat!("ZynixBrowser/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| FilterError::Network(e.to_string()))?;

    let mut req = client.get(&url).header(
        reqwest::header::ACCEPT,
        "text/plain, */*;q=0.1",
    );
    if let Some(etag) = etag {
        req = req.header(reqwest::header::IF_NONE_MATCH, etag);
    }
    if let Some(lm) = last_modified {
        req = req.header(reqwest::header::IF_MODIFIED_SINCE, lm);
    }

    let send = req.send();
    let resp = match cancel {
        Some(token) => tokio::select! {
            _ = token.cancelled() => return Err(FilterError::Cancelled),
            r = send => r.map_err(|e| network_error(e, &hop_error))?,
        },
        None => send.await.map_err(|e| network_error(e, &hop_error))?,
    };

    let final_url = resp.url().clone();
    check_public_https_hop(&final_url)?;

    if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(FetchedFilter {
            content: None,
            not_modified: true,
            final_url: final_url.to_string(),
            etag: header_value(&resp, "etag").or_else(|| etag.map(str::to_string)),
            last_modified: header_value(&resp, "last-modified")
                .or_else(|| last_modified.map(str::to_string)),
            rule_count: 0,
        });
    }
    if !resp.status().is_success() {
        return Err(FilterError::Network(format!(
            "server responded with HTTP {}",
            resp.status().as_u16()
        )));
    }
    if let Some(len) = resp.content_length() {
        if len > MAX_FILTER_LIST_BYTES as u64 {
            return Err(FilterError::TooLarge {
                limit: MAX_FILTER_LIST_BYTES,
            });
        }
    }
    let etag_out = header_value(&resp, "etag");
    let lm_out = header_value(&resp, "last-modified");

    let mut body: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    loop {
        let next = match cancel {
            Some(token) => tokio::select! {
                _ = token.cancelled() => return Err(FilterError::Cancelled),
                n = stream.next() => n,
            },
            None => stream.next().await,
        };
        let Some(chunk) = next else { break };
        let chunk = chunk.map_err(|e| FilterError::Network(e.to_string()))?;
        if body.len().saturating_add(chunk.len()) > MAX_FILTER_LIST_BYTES {
            return Err(FilterError::TooLarge {
                limit: MAX_FILTER_LIST_BYTES,
            });
        }
        body.extend_from_slice(&chunk);
    }
    let text = String::from_utf8(body)
        .map_err(|_| FilterError::InvalidContent("body is not valid UTF-8 text".into()))?;
    let rule_count = validate_filter_text(&text)?;
    Ok(FetchedFilter {
        content: Some(text),
        not_modified: false,
        final_url: final_url.to_string(),
        etag: etag_out,
        last_modified: lm_out,
        rule_count,
    })
}

fn network_error(err: reqwest::Error, hop_error: &Arc<std::sync::Mutex<Option<FilterError>>>) -> FilterError {
    if let Some(e) = hop_error.lock().unwrap().take() {
        return e;
    }
    if err.is_timeout() {
        FilterError::Network("request timed out".into())
    } else {
        FilterError::Network(err.without_url().to_string())
    }
}

/// Coordinates filter-list state in [`BrowserDb`] with fetching and updating.
pub struct FilterManager {
    db: Arc<BrowserDb>,
}

impl FilterManager {
    pub fn new(db: Arc<BrowserDb>) -> Self {
        Self { db }
    }

    pub fn db(&self) -> &Arc<BrowserDb> {
        &self.db
    }

    fn persist_err(e: impl std::fmt::Display) -> FilterError {
        FilterError::Persistence(e.to_string())
    }

    /// Apply the outcome of a fetch attempt to the database. On any failure the previously
    /// cached valid list stays active and the list is marked `CachedFallback` (or `Failed` if
    /// there is no cache yet). Returns the resulting state.
    pub fn apply_fetch_result(
        &self,
        list_id: &str,
        result: Result<FetchedFilter, FilterError>,
    ) -> Result<FilterListState, FilterError> {
        let def = self
            .db
            .filter_list(list_id)
            .map_err(Self::persist_err)?
            .ok_or_else(|| FilterError::UnknownList(list_id.to_string()))?;
        let existing = self.db.filter_cache(list_id).map_err(Self::persist_err)?;

        struct Prepared {
            content: Option<String>,
            etag: Option<String>,
            last_modified: Option<String>,
            rule_count: u32,
            fetched_at: i64,
            final_url: String,
        }

        let prepared: Result<Prepared, FilterError> = (|| {
            let fetched = result?;
            let now = now_ms();
            if fetched.not_modified {
                let cache = existing.clone().ok_or_else(|| {
                    FilterError::Parse("server answered 304 but no cached list exists".into())
                })?;
                return Ok(Prepared {
                    content: None,
                    etag: fetched.etag.or(cache.etag),
                    last_modified: fetched.last_modified.or(cache.last_modified),
                    rule_count: cache.rule_count,
                    fetched_at: now,
                    final_url: fetched.final_url,
                });
            }
            let content = fetched
                .content
                .ok_or_else(|| FilterError::Parse("update had neither content nor 304".into()))?;
            let rule_count = validate_filter_text(&content)?;
            Ok(Prepared {
                content: Some(content),
                etag: fetched.etag,
                last_modified: fetched.last_modified,
                rule_count,
                fetched_at: now,
                final_url: fetched.final_url,
            })
        })();

        match prepared {
            Ok(p) => {
                let cache = FilterListCache {
                    list_id: list_id.to_string(),
                    content: p.content.unwrap_or_else(|| {
                        existing.as_ref().map(|c| c.content.clone()).unwrap_or_default()
                    }),
                    etag: p.etag,
                    last_modified: p.last_modified,
                    fetched_at: p.fetched_at,
                    rule_count: p.rule_count,
                };
                self.db
                    .put_filter_cache(&cache, Some(&p.final_url))
                    .map_err(Self::persist_err)?;
                self.db
                    .set_filter_status(
                        list_id,
                        FilterStatus::UpToDate,
                        Some(p.fetched_at),
                        p.rule_count,
                        false,
                        None,
                        Some(&p.final_url),
                    )
                    .map_err(Self::persist_err)?;
            }
            Err(err) => {
                let error_text = err.to_string();
                let (using_cache, rule_count, last_updated, final_url) = match &existing {
                    Some(c) => (
                        true,
                        c.rule_count,
                        Some(c.fetched_at),
                        self.db.filter_cache_final_url(list_id).ok().flatten(),
                    ),
                    None => (false, 0, None, None),
                };
                self.db
                    .set_filter_status(
                        list_id,
                        if using_cache {
                            FilterStatus::CachedFallback
                        } else {
                            FilterStatus::Failed
                        },
                        last_updated,
                        rule_count,
                        using_cache,
                        Some(&error_text),
                        final_url.as_deref(),
                    )
                    .map_err(Self::persist_err)?;
            }
        }
        let _ = def;
        self.db
            .filter_state(list_id)
            .map_err(Self::persist_err)?
            .ok_or_else(|| FilterError::UnknownList(list_id.to_string()))
    }

    /// Fetch and apply an update for one list (manual "Update now" or scheduled).
    pub async fn refresh_list(
        &self,
        list_id: &str,
        cancel: Option<&CancellationToken>,
    ) -> Result<FilterListState, FilterError> {
        let def = self
            .db
            .filter_list(list_id)
            .map_err(Self::persist_err)?
            .ok_or_else(|| FilterError::UnknownList(list_id.to_string()))?;
        if cancel.is_some_and(|c| c.is_cancelled()) {
            return Err(FilterError::Cancelled);
        }
        let cache = self.db.filter_cache(list_id).map_err(Self::persist_err)?;
        let result = fetch_filter_list(
            &def.url,
            cache.as_ref().and_then(|c| c.etag.as_deref()),
            cache.as_ref().and_then(|c| c.last_modified.as_deref()),
            cancel,
        )
        .await;
        if matches!(result, Err(FilterError::Cancelled)) {
            // Do not rewrite the status for a cancelled-in-flight fetch beyond leaving the
            // cached list in place.
            return Err(FilterError::Cancelled);
        }
        self.apply_fetch_result(list_id, result)
    }

    /// Refresh every enabled list in order. Cancellation stops before the next list; the
    /// in-flight list returns `Cancelled` and keeps its cached copy.
    pub async fn refresh_enabled_lists(
        &self,
        cancel: &CancellationToken,
    ) -> Vec<(String, Result<FilterListState, FilterError>)> {
        let mut out = Vec::new();
        let lists = match self.db.filter_lists() {
            Ok(l) => l,
            Err(e) => {
                out.push((String::new(), Err(Self::persist_err(e))));
                return out;
            }
        };
        for def in lists.into_iter().filter(|l| l.enabled) {
            if cancel.is_cancelled() {
                break;
            }
            let res = self.refresh_list(&def.id, Some(cancel)).await;
            out.push((def.id, res));
            if cancel.is_cancelled() {
                break;
            }
        }
        out
    }

    /// Load all enabled cached lists and build a content blocker. Invalid cached lists are
    /// skipped rather than poisoning the whole engine.
    pub fn build_blocker(&self) -> Result<ContentBlocker, FilterError> {
        let mut lists: Vec<(String, String)> = Vec::new();
        for def in self.db.filter_lists().map_err(Self::persist_err)? {
            if !def.enabled {
                continue;
            }
            if let Some(cache) = self.db.filter_cache(&def.id).map_err(Self::persist_err)? {
                if validate_filter_text(&cache.content).is_ok() {
                    lists.push((def.id, cache.content));
                } else {
                    tracing::warn!(list = %def.id, "skipping cached filter list that fails validation");
                }
            }
        }
        let exceptions: Vec<String> = self
            .db
            .site_exceptions()
            .map_err(Self::persist_err)?
            .into_iter()
            .map(|e| e.site)
            .collect();
        ContentBlocker::build(&lists, exceptions)
    }
}

/// Thread-safe content blocker built from the enabled, cached lists.
pub struct ContentBlocker {
    engine: adblock::Engine,
    exceptions: RwLock<HashSet<String>>,
    list_count: usize,
    rule_count: u32,
}

impl std::fmt::Debug for ContentBlocker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContentBlocker")
            .field("list_count", &self.list_count)
            .field("rule_count", &self.rule_count)
            .finish_non_exhaustive()
    }
}

impl ContentBlocker {
    /// Build an engine from `(list_id, text)` pairs. Any list failing validation fails the build.
    pub fn build(
        lists: &[(String, String)],
        exceptions: impl IntoIterator<Item = String>,
    ) -> Result<Self, FilterError> {
        let mut set = adblock::lists::FilterSet::new(false);
        let mut rule_count = 0u32;
        for (id, content) in lists {
            let rules = validate_filter_text(content)?;
            if rules > MAX_FILTER_RULES_PER_LIST {
                return Err(FilterError::TooManyRules(format!(
                    "list {id} exceeds the rule limit"
                )));
            }
            rule_count = rule_count.saturating_add(rules);
            set.add_filter_list(content.clone(), adblock::lists::ParseOptions::default());
        }
        let engine = adblock::Engine::new_with_filter_set(set);
        let exceptions = exceptions
            .into_iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        Ok(Self {
            engine,
            exceptions: RwLock::new(exceptions),
            list_count: lists.len(),
            rule_count,
        })
    }

    /// An empty blocker (no lists) — used before the first list download and in tests.
    pub fn empty() -> Self {
        Self::build(&[], std::iter::empty()).expect("empty blocker builds")
    }

    pub fn list_count(&self) -> usize {
        self.list_count
    }

    pub fn rule_count(&self) -> u32 {
        self.rule_count
    }

    /// Record or clear a whole-site shield exception in memory. Callers persist it through
    /// [`BrowserDb::add_site_exception`] / [`BrowserDb::remove_site_exception`].
    pub fn set_site_excepted(&self, site: &str, excepted: bool) {
        let site = site.trim().to_ascii_lowercase();
        if site.is_empty() {
            return;
        }
        let mut guard = self.exceptions.write().unwrap();
        if excepted {
            guard.insert(site);
        } else {
            guard.remove(&site);
        }
    }

    pub fn is_site_excepted(&self, site: &str) -> bool {
        let site = site.trim().to_ascii_lowercase();
        self.exceptions.read().unwrap().contains(&site)
    }

    /// Whether the page URL belongs to a whole-site exception. An exception saved for
    /// `example.com` also covers its subdomains (`www.example.com`), matching how the shield
    /// toggle is presented (one site = host plus its subdomains). It never covers sibling
    /// registrable domains.
    pub fn is_excepted_url(&self, url: &str) -> bool {
        let Ok(parsed) = Url::parse(url) else {
            return false;
        };
        if !matches!(parsed.scheme(), "http" | "https") {
            return false;
        }
        let Some(host) = parsed.host_str() else {
            return false;
        };
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let exceptions = self.exceptions.read().unwrap();
        if exceptions.contains(&host) {
            return true;
        }
        // Walk parent domains: a.b.example.com -> b.example.com -> example.com (never the TLD).
        let mut rest = host.as_str();
        while let Some((_, parent)) = rest.split_once('.') {
            if !parent.contains('.') {
                break;
            }
            if exceptions.contains(parent) {
                return true;
            }
            rest = parent;
        }
        false
    }

    /// Network check for a subresource request. Never blocks top-level documents or non-HTTP(S)
    /// requests. `source_url` is the page initiating the request (empty for navigations).
    pub fn should_block(
        &self,
        url: &str,
        source_url: &str,
        request_type: &str,
        method: &str,
    ) -> bool {
        let rt = request_type.to_ascii_lowercase();
        if matches!(rt.as_str(), "document" | "main_frame") {
            return false;
        }
        let scheme_ok = |u: &str| {
            Url::parse(u)
                .map(|p| matches!(p.scheme(), "http" | "https"))
                .unwrap_or(false)
        };
        if !scheme_ok(url) {
            return false;
        }
        if !source_url.is_empty() {
            if !scheme_ok(source_url) || self.is_excepted_url(source_url) {
                return false;
            }
        } else if self.is_excepted_url(url) {
            return false;
        }
        match adblock::request::Request::new(url, source_url, &rt, method) {
            Ok(req) => self.engine.check_network_request(&req).should_block(),
            Err(_) => false,
        }
    }

    /// Cosmetic filtering script for a page. Returns `None` for non-HTTP(S) pages and for
    /// sites with a whole-site shield exception. The script guards itself with
    /// `window.top === window`, so it only applies cosmetic rules in the intended top-level
    /// page context and never inside sub-frames.
    pub fn content_script_for_url(&self, page_url: &str) -> Option<String> {
        let parsed = Url::parse(page_url).ok()?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return None;
        }
        if self.is_excepted_url(page_url) {
            return None;
        }
        let resources = self.engine.url_cosmetic_resources(page_url);
        if resources.hide_selectors.is_empty() && resources.injected_script.is_empty() {
            return None;
        }
        let mut script = String::from(
            "(function(){try{if(window.top!==window)return;if(location.protocol!=='http:'&&location.protocol!=='https:')return;",
        );
        if !resources.hide_selectors.is_empty() {
            let mut selectors: Vec<&String> = resources.hide_selectors.iter().collect();
            selectors.sort();
            let json = serde_json::to_string(&selectors).ok()?;
            script.push_str(
                "var s=",
            );
            script.push_str(&json);
            script.push_str(
                ";var st=document.createElement('style');st.setAttribute('data-zynix-cosmetic','');st.textContent=s.join(',')+'{display:none !important}';var h=document.head||document.documentElement;if(h){h.appendChild(st)};",
            );
        }
        if !resources.injected_script.is_empty() {
            script.push_str(&resources.injected_script);
            script.push('\n');
        }
        script.push_str("}catch(e){}})();");
        Some(script)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeded_db() -> Arc<BrowserDb> {
        let db = Arc::new(BrowserDb::open_in_memory().unwrap());
        db.seed_default_filter_lists().unwrap();
        db
    }

    #[test]
    fn builtin_lists_are_https_public_and_enabled_by_default() {
        let lists = default_filter_lists();
        assert_eq!(lists.len(), 3);
        assert!(lists.iter().all(|l| l.builtin && l.enabled));
        assert_eq!(lists[0].url, EASYLIST_URL);
        let names: Vec<&str> = lists.iter().map(|l| l.name.as_str()).collect();
        assert!(names.iter().any(|n| *n == "EasyList"));
        assert!(names.iter().any(|n| *n == "EasyPrivacy"));
        assert!(names.iter().any(|n| n.contains("Annoyances")));
        for l in &lists {
            assert!(validate_list_url_static(&l.url).is_ok(), "{}", l.url);
        }
        // Unique ids and urls.
        let ids: HashSet<&str> = lists.iter().map(|l| l.id.as_str()).collect();
        assert_eq!(ids.len(), lists.len());
    }

    #[test]
    fn custom_list_urls_require_https_public_hosts_without_credentials() {
        for bad in [
            "http://example.com/list.txt",
            "ftp://example.com/list.txt",
            "file:///C:/list.txt",
            "https://user:pass@example.com/list.txt",
            "https://user@example.com/list.txt",
            "https://localhost/list.txt",
            "https://foo.localhost/list.txt",
            "https://127.0.0.1/list.txt",
            "https://10.0.0.1/list.txt",
            "https://172.16.5.4/list.txt",
            "https://192.168.1.10/list.txt",
            "https://169.254.169.254/latest/meta-data",
            "https://[::1]/list.txt",
            "https://[fe80::1]/list.txt",
            "https://[fc00::1]/list.txt",
            "https://[::ffff:127.0.0.1]/list.txt",
            "https://0.0.0.0/list.txt",
            "https://100.64.0.1/list.txt",
            "https://intranet/list.txt",
            "https://nas.local/list.txt",
            "https://printer.internal/list.txt",
            "https://example.com/a b.txt",
            "",
            "not a url",
        ] {
            assert!(
                validate_list_url_static(bad).is_err(),
                "should reject {bad}"
            );
        }
        assert_eq!(
            validate_list_url_static("https://lists.example.org/ads.txt").unwrap(),
            "https://lists.example.org/ads.txt"
        );
        assert!(validate_list_url_static("https://8.8.8.8/list.txt").is_ok());
        assert!(validate_list_url_static("https://sub.example.co.uk:8443/x.txt").is_ok());
    }

    #[test]
    fn public_ip_classification() {
        for ip in ["8.8.8.8", "1.1.1.1", "93.184.216.34", "2606:4700:4700::1111"] {
            assert!(is_public_ip(ip.parse().unwrap()), "{ip} should be public");
        }
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.0.1",
            "169.254.1.1",
            "0.0.0.0",
            "100.64.1.1",
            "192.0.2.1",
            "198.51.100.1",
            "203.0.113.1",
            "198.18.0.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "fd12:3456::1",
            "ff02::1",
            "2001:db8::1",
            "::ffff:192.168.1.1",
        ] {
            assert!(!is_public_ip(ip.parse().unwrap()), "{ip} should be non-public");
        }
    }

    #[test]
    fn rule_counting_and_validation() {
        let text = "! comment\n[Adblock Plus 2.0]\n||ads.example^$third-party\n\n##.banner-ad\nexample.com##.ad\n";
        assert_eq!(count_filter_rules(text), 3);
        assert_eq!(validate_filter_text(text).unwrap(), 3);
        assert!(validate_filter_text("").is_err());
        assert!(validate_filter_text("! only comments\n[Adblock]\n").is_err());
        assert!(validate_filter_text("<!DOCTYPE html><html><body>404</body></html>").is_err());
        assert!(validate_filter_text("||ads.example^\0").is_err());
        let too_many = "||ads.example^\n".repeat((MAX_FILTER_RULES_PER_LIST as usize) + 1);
        assert!(matches!(
            validate_filter_text(&too_many),
            Err(FilterError::TooManyRules(_))
        ));
    }

    #[test]
    fn successful_update_stores_cache_and_state_then_304_reuses_it() {
        let db = seeded_db();
        let mgr = FilterManager::new(db.clone());
        let fetched = FetchedFilter {
            content: Some("||tracker.example^\n##.ad-box\n".into()),
            not_modified: false,
            final_url: "https://easylist.to/easylist/easylist.txt".into(),
            etag: Some("\"abc\"".into()),
            last_modified: None,
            rule_count: 2,
        };
        let state = mgr.apply_fetch_result("easylist", Ok(fetched)).unwrap();
        assert_eq!(state.status, FilterStatus::UpToDate);
        assert_eq!(state.rule_count, 2);
        assert!(!state.using_cache);
        assert!(state.last_updated.is_some());
        assert!(state.last_error.is_none());
        let cache = db.filter_cache("easylist").unwrap().unwrap();
        assert!(cache.content.contains("tracker.example"));
        assert_eq!(cache.etag.as_deref(), Some("\"abc\""));

        // 304 reuses cached content.
        let not_modified = FetchedFilter {
            content: None,
            not_modified: true,
            final_url: "https://easylist.to/easylist/easylist.txt".into(),
            etag: Some("\"abc\"".into()),
            last_modified: None,
            rule_count: 0,
        };
        let state = mgr.apply_fetch_result("easylist", Ok(not_modified)).unwrap();
        assert_eq!(state.status, FilterStatus::UpToDate);
        assert_eq!(state.rule_count, 2);
        assert_eq!(db.filter_cache("easylist").unwrap().unwrap().content, cache.content);
    }

    #[test]
    fn failed_update_keeps_last_valid_cache() {
        let db = seeded_db();
        let mgr = FilterManager::new(db.clone());
        let good = FetchedFilter {
            content: Some("||ads.example^\n||tracker.example^\n".into()),
            not_modified: false,
            final_url: EASYLIST_URL.into(),
            etag: None,
            last_modified: None,
            rule_count: 2,
        };
        mgr.apply_fetch_result("easylist", Ok(good)).unwrap();

        // Network failure after a good cache: state shows cached fallback, cache intact.
        let state = mgr
            .apply_fetch_result("easylist", Err(FilterError::Network("offline".into())))
            .unwrap();
        assert_eq!(state.status, FilterStatus::CachedFallback);
        assert!(state.using_cache);
        assert_eq!(state.rule_count, 2);
        assert_eq!(state.last_error.as_deref(), Some("network error: offline"));
        assert!(state.last_updated.is_some());
        let cache = db.filter_cache("easylist").unwrap().unwrap();
        assert_eq!(cache.content, "||ads.example^\n||tracker.example^\n");

        // Invalid (oversized/HTML) update also keeps the cache.
        let html = FetchedFilter {
            content: Some("<!DOCTYPE html><html>error</html>".into()),
            not_modified: false,
            final_url: EASYLIST_URL.into(),
            etag: None,
            last_modified: None,
            rule_count: 0,
        };
        let state = mgr.apply_fetch_result("easylist", Ok(html)).unwrap();
        assert_eq!(state.status, FilterStatus::CachedFallback);
        assert_eq!(db.filter_cache("easylist").unwrap().unwrap().content, "||ads.example^\n||tracker.example^\n");

        // A later success replaces the cache and clears the error.
        let newer = FetchedFilter {
            content: Some("||newads.example^\n".into()),
            not_modified: false,
            final_url: EASYLIST_URL.into(),
            etag: Some("v2".into()),
            last_modified: None,
            rule_count: 1,
        };
        let state = mgr.apply_fetch_result("easylist", Ok(newer)).unwrap();
        assert_eq!(state.status, FilterStatus::UpToDate);
        assert!(!state.using_cache);
        assert_eq!(state.last_error, None);
        assert_eq!(db.filter_cache("easylist").unwrap().unwrap().content, "||newads.example^\n");
    }

    #[test]
    fn failure_without_cache_marks_list_failed() {
        let db = seeded_db();
        let mgr = FilterManager::new(db);
        let state = mgr
            .apply_fetch_result("easyprivacy", Err(FilterError::Network("dns".into())))
            .unwrap();
        assert_eq!(state.status, FilterStatus::Failed);
        assert!(!state.using_cache);
        assert_eq!(state.rule_count, 0);
        assert!(state.last_error.is_some());
        // 304 without a cache is treated as a failure.
        let nm = FetchedFilter {
            content: None,
            not_modified: true,
            final_url: EASYPRIVACY_URL.into(),
            etag: None,
            last_modified: None,
            rule_count: 0,
        };
        let state = mgr.apply_fetch_result("easyprivacy", Ok(nm)).unwrap();
        assert_eq!(state.status, FilterStatus::Failed);
    }

    #[test]
    fn unknown_list_is_an_error() {
        let mgr = FilterManager::new(seeded_db());
        assert!(matches!(
            mgr.apply_fetch_result("nope", Err(FilterError::Cancelled)),
            Err(FilterError::UnknownList(_))
        ));
    }

    #[test]
    fn blocker_blocks_ads_and_honours_site_exceptions() {
        let lists = vec![(
            "test".to_string(),
            "||ads.example^\n||tracker.example^\n##.sponsored-box\nexample.com##.custom-ad\n".to_string(),
        )];
        let blocker = ContentBlocker::build(&lists, std::iter::empty()).unwrap();
        assert_eq!(blocker.list_count(), 1);
        assert_eq!(blocker.rule_count(), 4);

        // Third-party ad script blocked.
        assert!(blocker.should_block(
            "https://ads.example/banner.js",
            "https://news.example.com/article",
            "script",
            "GET"
        ));
        // Top-level document navigation is never blocked.
        assert!(!blocker.should_block(
            "https://ads.example/",
            "",
            "document",
            "GET"
        ));
        assert!(!blocker.should_block(
            "https://tracker.example/x",
            "",
            "main_frame",
            "GET"
        ));
        // Unrelated subresource allowed.
        assert!(!blocker.should_block(
            "https://cdn.news.example.com/app.js",
            "https://news.example.com/",
            "script",
            "GET"
        ));
        // Non-HTTP(S) requests allowed.
        assert!(!blocker.should_block("zynix://newtab", "https://news.example.com/", "document", "GET"));
        // First-party ad path? Rule is host-based regardless of party unless third-party.
        assert!(blocker.should_block(
            "https://ads.example/x",
            "https://ads.example/",
            "image",
            "GET"
        ));

        // Whole-site exception disables blocking for that site only.
        blocker.set_site_excepted("news.example.com", true);
        assert!(!blocker.should_block(
            "https://ads.example/banner.js",
            "https://news.example.com/article",
            "script",
            "GET"
        ));
        assert!(blocker.should_block(
            "https://ads.example/banner.js",
            "https://other.example.org/",
            "script",
            "GET"
        ));
        blocker.set_site_excepted("NEWS.EXAMPLE.COM", false);
        assert!(blocker.should_block(
            "https://ads.example/banner.js",
            "https://news.example.com/article",
            "script",
            "GET"
        ));
    }

    #[test]
    fn cosmetic_script_is_scoped_to_http_pages_and_exceptions() {
        let lists = vec![(
            "test".to_string(),
            "##.ad-banner\nexample.com##.custom-ad\n||ads.example^$script\n".to_string(),
        )];
        let blocker = ContentBlocker::build(&lists, std::iter::empty()).unwrap();

        let script = blocker
            .content_script_for_url("https://example.com/page")
            .expect("example.com has cosmetic rules");
        assert!(script.contains("window.top!==window"));
        assert!(script.contains(".custom-ad"));
        assert!(script.contains("display:none !important"));
        assert!(script.contains("data-zynix-cosmetic"));

        // No script for internal pages or non-HTTP schemes.
        assert!(blocker.content_script_for_url("zynix://newtab").is_none());
        assert!(blocker.content_script_for_url("about:blank").is_none());
        assert!(blocker.content_script_for_url("file:///C:/x.html").is_none());

        // Whole-site exception suppresses cosmetic filtering for the site.
        blocker.set_site_excepted("example.com", true);
        assert!(blocker.content_script_for_url("https://www.example.com/page").is_none());
        assert!(blocker.should_block("https://ads.example/x.js", "https://www.example.com/", "script", "GET") == false);
    }

    #[test]
    fn blocker_build_failure_on_invalid_list() {
        let lists = vec![("bad".to_string(), "<html>nope</html>".to_string())];
        assert!(ContentBlocker::build(&lists, std::iter::empty()).is_err());
        assert_eq!(ContentBlocker::empty().rule_count(), 0);
        assert!(!ContentBlocker::empty().should_block("https://ads.example/x", "https://a.example/", "script", "GET"));
    }

    #[test]
    fn manager_builds_blocker_from_enabled_cached_lists_only() {
        let db = seeded_db();
        let mgr = FilterManager::new(db.clone());
        let fetched = FetchedFilter {
            content: Some("||ads.example^\n##.ad-box\n".into()),
            not_modified: false,
            final_url: EASYLIST_URL.into(),
            etag: None,
            last_modified: None,
            rule_count: 2,
        };
        mgr.apply_fetch_result("easylist", Ok(fetched)).unwrap();
        db.set_filter_enabled("easyprivacy", false).unwrap();
        db.set_filter_enabled("ublock-annoyances", false).unwrap();
        db.add_site_exception("excepted.example").unwrap();

        let blocker = mgr.build_blocker().unwrap();
        assert_eq!(blocker.list_count(), 1);
        assert_eq!(blocker.rule_count(), 2);
        assert!(blocker.is_site_excepted("excepted.example"));
        assert!(blocker.should_block("https://ads.example/a.js", "https://page.example/", "script", "GET"));

        // Disabling every list yields an empty blocker.
        db.set_filter_enabled("easylist", false).unwrap();
        let blocker = mgr.build_blocker().unwrap();
        assert_eq!(blocker.list_count(), 0);
        assert!(!blocker.should_block("https://ads.example/a.js", "https://page.example/", "script", "GET"));
    }

    #[test]
    fn cached_invalid_list_is_skipped_when_building_blocker() {
        let db = seeded_db();
        db.put_filter_cache(
            &FilterListCache {
                list_id: "easylist".to_string(),
                content: "<!DOCTYPE html><html>oops</html>".into(),
                etag: None,
                last_modified: None,
                fetched_at: 1,
                rule_count: 0,
            },
            None,
        )
        .unwrap();
        db.set_filter_enabled("easyprivacy", false).unwrap();
        db.set_filter_enabled("ublock-annoyances", false).unwrap();
        let mgr = FilterManager::new(db);
        let blocker = mgr.build_blocker().unwrap();
        assert_eq!(blocker.list_count(), 0);
    }

    #[tokio::test]
    async fn refresh_enabled_lists_stops_when_cancelled() {
        let db = seeded_db();
        let mgr = FilterManager::new(db);
        let token = CancellationToken::new();
        token.cancel();
        let results = mgr.refresh_enabled_lists(&token).await;
        assert!(results.is_empty(), "cancelled token must stop before any fetch");
        assert!(matches!(
            mgr.refresh_list("easylist", Some(&token)).await,
            Err(FilterError::Cancelled)
        ));
    }
}
