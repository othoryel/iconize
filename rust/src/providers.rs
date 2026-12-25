//! Online icon providers for Iconize.
//!
//! Port of `iconize/providers.py`: keyless, best-effort sources searched
//! in parallel. One provider being down (or unreachable from the user's
//! network) never breaks search, it just contributes no hits. HTTP goes
//! through the system `curl` binary, invoked with an argument array and
//! never through a shell, so the crate needs no async HTTP stack.

use crate::catalog;
use crate::config::{publish, BoxError};
use crate::core::Paths;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub provider: String,
    pub title: String,
    pub subtitle: String,
    pub download_url: String,
    pub preview_url: String,
}

impl Hit {
    /// Build a hit, dropping it when the download URL is not http(s).
    /// A missing or invalid preview falls back to the download URL.
    fn new(
        provider: &str,
        title: &str,
        subtitle: &str,
        preview_url: &str,
        download_url: &str,
    ) -> Option<Self> {
        let title = title.trim();
        let download_url = download_url.trim();
        if title.is_empty() || !valid_http_url(download_url) {
            return None;
        }
        let preview_url = preview_url.trim();
        Some(Self {
            provider: provider.to_owned(),
            title: title.to_owned(),
            subtitle: subtitle.trim().to_owned(),
            download_url: download_url.to_owned(),
            preview_url: if valid_http_url(preview_url) {
                preview_url.to_owned()
            } else {
                download_url.to_owned()
            },
        })
    }
}

const APPLE_SEARCH_URL: &str = "https://itunes.apple.com/search";
const ICONIFY_SEARCH_URL: &str = "https://api.iconify.design/search";
const SNAP_SEARCH_URL: &str = "https://api.snapcraft.io/v2/snaps/find";
const FLATHUB_SEARCH_URL: &str = "https://flathub.org/api/v2/search";
const WIKIMEDIA_API_URL: &str = "https://commons.wikimedia.org/w/api.php";
const OPENVERSE_SEARCH_URL: &str = "https://api.openverse.org/v1/images/";
const SIMPLE_ICONS_CATALOG_URL: &str =
    "https://cdn.jsdelivr.net/npm/simple-icons@latest/data/simple-icons.json";
const DEVICON_CATALOG_URL: &str =
    "https://cdn.jsdelivr.net/gh/devicons/devicon@master/devicon.json";
const DASHBOARD_ICONS_BASE: &str = "https://cdn.jsdelivr.net/gh/homarr-labs/dashboard-icons@main";
const SELF_HST_BASE: &str = "https://cdn.jsdelivr.net/gh/selfhst/icons@main/png";
const PAPIRUS_BASE: &str = "https://raw.githubusercontent.com/PapirusDevelopmentTeam/papirus-icon-theme/master/Papirus/64x64/apps";

const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;
const MAX_CATALOG_BYTES: usize = 20 * 1024 * 1024;
const MAX_PROFILE_BYTES: usize = 4_000_000;
const MAX_DOWNLOAD_BYTES: usize = 10 * 1024 * 1024;
const CATALOG_TTL_SECS: u64 = 7 * 24 * 3600;

pub fn provider_label(provider: &str) -> &str {
    match provider {
        "apple" => "Apple",
        "ios" => "iOS",
        "selfhst" => "selfh.st",
        "papirus" => "Papirus",
        "macosicons" => "macOSicons",
        "snapcraft" => "Snapcraft",
        "flathub" => "Flathub",
        "dashboard" => "Dashboard",
        "wikimedia" => "Wikimedia",
        "openverse" => "Openverse",
        "simpleicons" => "Simple Icons",
        "devicon" => "Devicon",
        "iconify" => "Iconify",
        other => other,
    }
}

fn clamp_limit(limit: usize) -> usize {
    limit.clamp(1, 25)
}

fn clean_query(query: &str) -> &str {
    query.trim()
}

fn long_enough(query: &str) -> bool {
    clean_query(query).chars().count() >= 2
}

/// Only plain http(s) URLs with a real host may reach curl or the cache.
/// Userinfo is rejected so credentials can never leak into a request,
/// a cache key or a log line.
fn valid_http_url(url: &str) -> bool {
    let url = url.trim();
    if url.is_empty()
        || url.contains(char::from(92))
        || url.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '"' | '<' | '>' | '`' | '{' | '}' | '|' | '^')
        })
    {
        return false;
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let Some((host, tail)) = rest.split_once(']') else {
            return false;
        };
        if host.is_empty()
            || !host.contains(':')
            || !host
                .chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'))
        {
            return false;
        }
        match tail.strip_prefix(':') {
            Some(port) => (host, Some(port)),
            None if tail.is_empty() => (host, None),
            None => return false,
        }
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    if !authority.starts_with('[')
        && (host.is_empty()
            || host.contains(':')
            || !host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')))
    {
        return false;
    }
    match port {
        None => true,
        Some(port) => port
            .parse::<u32>()
            .map(|port| (1..=65535).contains(&port))
            .unwrap_or(false),
    }
}

fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn query_url(base: &str, params: &[(&str, String)]) -> String {
    let pairs: Vec<String> = params
        .iter()
        .map(|(key, value)| format!("{}={}", percent_encode(key), percent_encode(value)))
        .collect();
    format!("{base}?{}", pairs.join("&"))
}

fn compact_alnum(value: &str) -> String {
    value
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn slug_candidates(query: &str) -> Vec<String> {
    let lowered = query.trim().to_lowercase();
    let mut hyphen = String::new();
    let mut last_dash = true;
    for c in lowered.chars() {
        if c.is_ascii_alphanumeric() {
            hyphen.push(c);
            last_dash = false;
        } else if !last_dash {
            hyphen.push('-');
            last_dash = true;
        }
    }
    let hyphen = hyphen.trim_matches('-').to_owned();
    let compact = compact_alnum(&lowered);
    let mut out = Vec::new();
    for slug in [hyphen, compact] {
        if !slug.is_empty() && !out.contains(&slug) {
            out.push(slug);
        }
    }
    out
}

fn title_matches(query: &str, title: &str) -> bool {
    let tokens: Vec<String> = query
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| token.len() >= 3)
        .map(str::to_owned)
        .collect();
    if tokens.is_empty() {
        return true;
    }
    let haystack: String = title
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect();
    tokens.iter().any(|token| haystack.contains(token.as_str()))
}

fn title_case(value: &str) -> String {
    value
        .split_whitespace()
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => {
                    first.to_uppercase().collect::<String>() + &chars.as_str().to_lowercase()
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn safe_segment(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn value_string(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(text)) => text.trim().to_owned(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

fn value_array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn value_i64(value: &Value, key: &str, default: i64) -> i64 {
    match value.get(key) {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|n| n as i64))
            .unwrap_or(default),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(default),
        _ => default,
    }
}

// --- curl transport --------------------------------------------------------

/// Run curl once. `None` covers every failure: bad URL, missing curl,
/// HTTP error, timeout, or a body over `max_bytes`.
fn run_curl(
    url: &str,
    timeout_secs: u64,
    max_bytes: usize,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    head: bool,
) -> Option<Vec<u8>> {
    if !valid_http_url(url) {
        return None;
    }
    let mut args: Vec<String> = vec![
        "-q".into(),
        "--globoff".into(),
        "--silent".into(),
        "--fail".into(),
        "--location".into(),
        "--max-redirs".into(),
        "5".into(),
        "--proto".into(),
        "=http,https".into(),
        "--proto-redir".into(),
        "=http,https".into(),
        "--connect-timeout".into(),
        timeout_secs.clamp(1, 10).to_string(),
        "--max-time".into(),
        timeout_secs.max(1).to_string(),
        "--user-agent".into(),
        "iconize/1.0".into(),
    ];
    if !head {
        args.push("--max-filesize".into());
        args.push(max_bytes.to_string());
    }
    for (name, value) in headers {
        args.push("--header".into());
        args.push(format!("{name}: {value}"));
    }
    if head {
        args.push("--head".into());
    }
    if body.is_some() {
        args.push("--request".into());
        args.push("POST".into());
        args.push("--data-binary".into());
        args.push("@-".into());
    }
    args.push(url.trim().to_owned());
    let mut child = Command::new("curl")
        .args(&args)
        .stdin(if body.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    if let Some(body) = body {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(body);
        }
    }
    use std::io::Read as _;
    let mut stdout = child.stdout.take()?;
    let mut output = Vec::new();
    let read_limit = u64::try_from(max_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    if stdout
        .by_ref()
        .take(read_limit)
        .read_to_end(&mut output)
        .is_err()
        || output.len() > max_bytes
    {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    let status = child.wait().ok()?;
    if !status.success() {
        return None;
    }
    Some(output)
}

fn get_json(url: &str, timeout_secs: u64, headers: &[(&str, &str)]) -> Option<Value> {
    let raw = run_curl(url, timeout_secs, MAX_JSON_BYTES, headers, None, false)?;
    serde_json::from_slice(&raw).ok()
}

fn post_json(url: &str, payload: &Value, timeout_secs: u64) -> Option<Value> {
    let body = serde_json::to_vec(payload).ok()?;
    let raw = run_curl(
        url,
        timeout_secs,
        MAX_JSON_BYTES,
        &[("Content-Type", "application/json")],
        Some(&body),
        false,
    )?;
    serde_json::from_slice(&raw).ok()
}

fn url_exists(url: &str, timeout_secs: u64) -> bool {
    run_curl(url, timeout_secs, 64 * 1024, &[], None, true).is_some()
}

fn catalog_items(value: Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items,
        Value::Object(mut map) => match map.remove("icons") {
            Some(Value::Array(items)) => items,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn read_catalog_file(path: &Path) -> Option<Value> {
    if fs::metadata(path)
        .map(|meta| meta.len() as usize)
        .unwrap_or(usize::MAX)
        > MAX_CATALOG_BYTES
    {
        return None;
    }
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn catalog_after_fetch(disk: &Path, fetched: Option<&[u8]>) -> Vec<Value> {
    if let Some(raw) = fetched {
        if let Ok(value) = serde_json::from_slice::<Value>(raw) {
            let items = catalog_items(value);
            if !items.is_empty() {
                if fs::read(disk).ok().as_deref() == Some(raw) {
                    let _ = fs::OpenOptions::new()
                        .write(true)
                        .open(disk)
                        .and_then(|file| file.set_modified(SystemTime::now()));
                } else if publish(disk, raw, 0o644).is_err() {
                    if let Some(existing) = read_catalog_file(disk) {
                        let existing_items = catalog_items(existing);
                        if !existing_items.is_empty() {
                            return existing_items;
                        }
                    }
                }
                return items;
            }
        }
    }
    read_catalog_file(disk)
        .map(catalog_items)
        .unwrap_or_default()
}

/// Fetch a JSON catalog, cached on disk in `paths.cache` for a week.
/// A stale copy beats nothing when the network is down.
fn get_catalog(name: &str, url: &str, cache: &Path) -> Vec<Value> {
    let disk = cache.join(format!("catalog-{name}.json"));
    let fresh = fs::metadata(&disk)
        .and_then(|meta| meta.modified())
        .map(|modified| {
            modified
                .elapsed()
                .map(|age| age.as_secs() < CATALOG_TTL_SECS)
                .unwrap_or(true)
        })
        .unwrap_or(false);
    if fresh {
        if let Some(value) = read_catalog_file(&disk) {
            return catalog_items(value);
        }
    }
    let _ = fs::create_dir_all(cache);
    let fetched = run_curl(url, 20, MAX_CATALOG_BYTES, &[], None, false);
    catalog_after_fetch(&disk, fetched.as_deref())
}

// --- Bundled macOSicons catalog --------------------------------------------

fn catalog_hit(entry: catalog::CatalogEntry) -> Option<Hit> {
    let subtitle = format!("@{}", entry.author);
    Hit::new(
        "macosicons",
        &entry.title,
        &subtitle,
        &entry.preview_url,
        &entry.download_url,
    )
}

fn search_macosicons(query: &str, limit: usize) -> Vec<Hit> {
    catalog::search(query, clamp_limit(limit))
        .into_iter()
        .filter_map(catalog_hit)
        .collect()
}

fn find_ascii_ci(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() || from > haystack.len() - needle.len() {
        return None;
    }
    (from..=haystack.len() - needle.len())
        .find(|&start| haystack[start..start + needle.len()].eq_ignore_ascii_case(needle))
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().map(|n| n != 0.0).unwrap_or(false),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        _ => false,
    }
}

fn macosicons_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let Some((host, path)) = rest.split_once('/') else {
        return false;
    };
    !path.is_empty()
        && !path.chars().any(char::is_whitespace)
        && host
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '.'))
        && host
            .strip_suffix(".macosicons.com")
            .map(|prefix| !prefix.is_empty())
            .unwrap_or(false)
        && valid_http_url(url)
}

/// Read a public profile's server-rendered `__NUXT_DATA__` list.
/// Page scripts are never executed; broken rows are skipped.
fn parse_profile(page: &str, author: &str) -> Vec<(String, String, String)> {
    let bytes = page.as_bytes();
    let Some(marker) = find_ascii_ci(bytes, b"__NUXT_DATA__", 0) else {
        return Vec::new();
    };
    let Some(tag_end) = bytes[marker..]
        .iter()
        .position(|&byte| byte == b'>')
        .map(|offset| marker + offset + 1)
    else {
        return Vec::new();
    };
    let Some(script_end) = find_ascii_ci(bytes, b"</script", tag_end) else {
        return Vec::new();
    };
    let text = page[tag_end..script_end].trim();
    let data: Value = match serde_json::from_str(text) {
        Ok(data) => data,
        Err(_) => {
            let unescaped = text
                .replace("&quot;", "\"")
                .replace("&#34;", "\"")
                .replace("&amp;", "&");
            match serde_json::from_str(&unescaped) {
                Ok(data) => data,
                Err(_) => return Vec::new(),
            }
        }
    };
    let Some(rows) = data.as_array() else {
        return Vec::new();
    };
    let at = |row: &Value, key: &str| -> Option<&Value> {
        let index = usize::try_from(row.get(key)?.as_u64()?).ok()?;
        rows.get(index)
    };
    let mut icons = Vec::new();
    for row in rows {
        if !row.is_object() || row.get("highResPngUrl").is_none() {
            continue;
        }
        let user = at(row, "usersName").and_then(Value::as_str).unwrap_or("");
        if user.to_lowercase() != author
            || !truthy(at(row, "approved"))
            || truthy(at(row, "isHidden"))
        {
            continue;
        }
        let title = at(row, "appName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let low = at(row, "lowResPngUrl")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let high = at(row, "highResPngUrl")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if title.is_empty() || !macosicons_url(low) || !macosicons_url(high) {
            continue;
        }
        icons.push((title.to_owned(), low.to_owned(), high.to_owned()));
    }
    icons
}

fn author_pack(author: &str) -> Vec<Hit> {
    if catalog::authors().iter().any(|(name, _)| *name == author) {
        return catalog::search(&format!("@{author}"), usize::MAX)
            .into_iter()
            .filter_map(catalog_hit)
            .collect();
    }
    let page_url = format!("https://macosicons.com/u/{}", percent_encode(author));
    let Some(raw) = run_curl(
        &page_url,
        10,
        MAX_PROFILE_BYTES,
        &[("Accept", "text/html")],
        None,
        false,
    ) else {
        return Vec::new();
    };
    let page = String::from_utf8_lossy(&raw);
    let subtitle = format!("@{author}");
    parse_profile(&page, author)
        .into_iter()
        .filter_map(|(title, low, high)| Hit::new("macosicons", &title, &subtitle, &low, &high))
        .collect()
}

// --- Apple / iOS -------------------------------------------------------------

fn apple_artwork_1024(url: &str) -> String {
    // Ask the CDN for 1024 and always PNG: JPG artwork has no transparency.
    if let Some(slash) = url.rfind('/') {
        let segment = &url[slash + 1..];
        if let Some(bb) = segment.find("bb.") {
            let (dims, ext) = (&segment[..bb], &segment[bb + 3..]);
            let dims_ok = dims
                .split_once('x')
                .map(|(w, h)| {
                    !w.is_empty()
                        && !h.is_empty()
                        && w.bytes().all(|b| b.is_ascii_digit())
                        && h.bytes().all(|b| b.is_ascii_digit())
                })
                .unwrap_or(false);
            if dims_ok && matches!(ext, "png" | "jpg" | "jpeg") {
                return format!("{}/1024x1024bb.png", &url[..slash]);
            }
        }
    }
    url.replace("512x512bb.jpg", "1024x1024bb.png")
        .replace("512x512bb", "1024x1024bb")
}

fn search_apple(query: &str, limit: usize, ios: bool) -> Vec<Hit> {
    let query = clean_query(query);
    if !long_enough(query) {
        return Vec::new();
    }
    let limit = clamp_limit(limit);
    let url = query_url(
        APPLE_SEARCH_URL,
        &[
            ("term", query.to_owned()),
            (
                "entity",
                if ios {
                    "software".into()
                } else {
                    "macSoftware".into()
                },
            ),
            ("limit", limit.to_string()),
        ],
    );
    let Some(data) = get_json(&url, 15, &[]) else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for item in value_array(&data, "results") {
        let title = value_string(item, "trackName");
        let artwork512 = value_string(item, "artworkUrl512");
        let artwork100 = value_string(item, "artworkUrl100");
        let artwork = if artwork512.is_empty() {
            &artwork100
        } else {
            &artwork512
        };
        let preview = if artwork100.is_empty() {
            artwork.as_str()
        } else {
            artwork100.as_str()
        };
        if let Some(hit) = Hit::new(
            if ios { "ios" } else { "apple" },
            &title,
            &value_string(item, "artistName"),
            preview,
            &apple_artwork_1024(artwork),
        ) {
            hits.push(hit);
        }
        if hits.len() >= limit {
            break;
        }
    }
    hits
}

// --- Snapcraft ---------------------------------------------------------------

fn search_snapcraft(query: &str, limit: usize) -> Vec<Hit> {
    let query = clean_query(query);
    if !long_enough(query) {
        return Vec::new();
    }
    let limit = clamp_limit(limit);
    let url = query_url(
        SNAP_SEARCH_URL,
        &[
            ("q", query.to_owned()),
            ("fields", "title,media,summary".into()),
        ],
    );
    let Some(data) = get_json(&url, 12, &[("Snap-Device-Series", "16")]) else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for item in value_array(&data, "results") {
        let snap = item.get("snap").cloned().unwrap_or(Value::Null);
        let name = value_string(item, "name");
        let mut title = value_string(&snap, "title");
        if title.is_empty() {
            title = name.clone();
        }
        let mut best: Option<(i64, String)> = None;
        for media in value_array(&snap, "media") {
            if value_string(media, "type") != "icon" {
                continue;
            }
            let icon_url = value_string(media, "url");
            if icon_url.is_empty() {
                continue;
            }
            let width = value_i64(media, "width", 0);
            if best
                .as_ref()
                .map(|(best_width, _)| width > *best_width)
                .unwrap_or(true)
            {
                best = Some((width, icon_url));
            }
        }
        let Some((_, icon_url)) = best else { continue };
        let mut subtitle = value_string(&snap, "summary");
        if subtitle.is_empty() {
            subtitle = name;
        }
        if let Some(hit) = Hit::new("snapcraft", &title, &subtitle, &icon_url, &icon_url) {
            hits.push(hit);
        }
        if hits.len() >= limit {
            break;
        }
    }
    hits
}

// --- Flathub -----------------------------------------------------------------

fn search_flathub(query: &str, limit: usize) -> Vec<Hit> {
    let query = clean_query(query);
    if !long_enough(query) {
        return Vec::new();
    }
    let limit = clamp_limit(limit);
    let Some(data) = post_json(
        FLATHUB_SEARCH_URL,
        &json!({"query": query, "filters": []}),
        12,
    ) else {
        return Vec::new();
    };
    let items = ["hits", "results", "apps"]
        .iter()
        .map(|key| value_array(&data, key))
        .find(|items| !items.is_empty())
        .unwrap_or(&[]);
    let mut hits = Vec::new();
    for item in items {
        let mut title = value_string(item, "name");
        if title.is_empty() {
            title = value_string(item, "title");
        }
        let icon = ["icon", "icon_url", "iconUrl"]
            .iter()
            .map(|key| value_string(item, key))
            .find(|icon| !icon.is_empty())
            .unwrap_or_default();
        let app_id = ["app_id", "id"]
            .iter()
            .map(|key| value_string(item, key))
            .find(|id| !id.is_empty())
            .unwrap_or_default();
        let subtitle = [
            value_string(item, "summary"),
            value_string(item, "developer_name"),
            app_id,
        ]
        .into_iter()
        .find(|text| !text.is_empty())
        .unwrap_or_default();
        if let Some(hit) = Hit::new("flathub", &title, &subtitle, &icon, &icon) {
            hits.push(hit);
        }
        if hits.len() >= limit {
            break;
        }
    }
    hits
}

// --- Dashboard Icons ----------------------------------------------------------

fn search_dashboard(query: &str, limit: usize) -> Vec<Hit> {
    let query = clean_query(query);
    if !long_enough(query) {
        return Vec::new();
    }
    let mut candidates: Vec<(String, String, String)> = Vec::new();
    for slug in slug_candidates(query) {
        for ext in ["png", "svg"] {
            candidates.push((
                slug.clone(),
                ext.to_owned(),
                format!("{DASHBOARD_ICONS_BASE}/{ext}/{slug}.{ext}"),
            ));
        }
    }
    let handles: Vec<_> = candidates
        .iter()
        .map(|(_, _, url)| {
            let url = url.clone();
            thread::spawn(move || url_exists(&url, 6))
        })
        .collect();
    let mut hits = Vec::new();
    for ((slug, ext, url), handle) in candidates.into_iter().zip(handles) {
        if !handle.join().unwrap_or(false) {
            continue;
        }
        let title = title_case(&slug.replace('-', " "));
        let subtitle = format!("Dashboard Icons \u{b7} {}", ext.to_uppercase());
        if let Some(hit) = Hit::new("dashboard", &title, &subtitle, &url, &url) {
            hits.push(hit);
        }
    }
    hits.truncate(clamp_limit(limit));
    hits
}

// --- Wikimedia Commons ---------------------------------------------------------

fn search_wikimedia(query: &str, limit: usize) -> Vec<Hit> {
    let query = clean_query(query);
    if !long_enough(query) {
        return Vec::new();
    }
    let limit = clamp_limit(limit);
    let url = query_url(
        WIKIMEDIA_API_URL,
        &[
            ("action", "query".into()),
            ("format", "json".into()),
            ("generator", "search".into()),
            ("gsrsearch", format!("{query} icon")),
            ("gsrnamespace", "6".into()),
            ("gsrlimit", (limit * 2).to_string()),
            ("prop", "imageinfo".into()),
            ("iiprop", "url|size|mime".into()),
            ("iiurlwidth", "256".into()),
        ],
    );
    let Some(data) = get_json(&url, 12, &[]) else {
        return Vec::new();
    };
    let mut pages: Vec<&Value> = match data.get("query").and_then(|query| query.get("pages")) {
        Some(Value::Object(map)) => map.values().collect(),
        Some(Value::Array(items)) => items.iter().collect(),
        _ => Vec::new(),
    };
    pages.sort_by_key(|page| value_i64(page, "index", 999));
    let mut hits = Vec::new();
    for page in pages {
        let raw_title = value_string(page, "title");
        let title = raw_title.strip_prefix("File:").unwrap_or(&raw_title).trim();
        let Some(info) = value_array(page, "imageinfo").first() else {
            continue;
        };
        if title.is_empty() || !title_matches(query, title) {
            continue;
        }
        let mime = value_string(info, "mime");
        let width = value_i64(info, "width", 0);
        let height = value_i64(info, "height", 0);
        if !matches!(mime.as_str(), "image/png" | "image/svg+xml") || width < 128 || height < 128 {
            continue;
        }
        let ratio = width as f64 / height.max(1) as f64;
        if !(0.5..=2.0).contains(&ratio) {
            continue;
        }
        let download = value_string(info, "url");
        let download = download.split('?').next().unwrap_or("");
        let thumb = value_string(info, "thumburl");
        let preview = thumb.split('?').next().unwrap_or("");
        let preview = if preview.is_empty() {
            download
        } else {
            preview
        };
        let mut clean_title = title.to_owned();
        for ext in [".png", ".svg"] {
            if clean_title.to_lowercase().ends_with(ext) {
                clean_title.truncate(clean_title.len() - ext.len());
                break;
            }
        }
        let clean_title = clean_title.replace('_', " ");
        let subtitle = format!("Wikimedia Commons \u{b7} {width}\u{d7}{height}");
        if let Some(hit) = Hit::new("wikimedia", &clean_title, &subtitle, preview, download) {
            hits.push(hit);
        }
        if hits.len() >= limit {
            break;
        }
    }
    hits
}

// --- Openverse ------------------------------------------------------------------

fn search_openverse(query: &str, limit: usize) -> Vec<Hit> {
    let query = clean_query(query);
    if !long_enough(query) {
        return Vec::new();
    }
    let limit = clamp_limit(limit);
    let url = query_url(
        OPENVERSE_SEARCH_URL,
        &[
            ("q", format!("{query} icon")),
            ("page_size", (limit * 2).to_string()),
            ("license_type", "all".into()),
            ("filter_dead", "false".into()),
        ],
    );
    let Some(data) = get_json(&url, 12, &[]) else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for item in value_array(&data, "results") {
        let title = value_string(item, "title");
        let download = value_string(item, "url");
        let filetype = value_string(item, "filetype").to_lowercase();
        let width = value_i64(item, "width", 0);
        if !matches!(filetype.as_str(), "png" | "svg")
            || (width != 0 && width < 128)
            || !title_matches(query, &title)
        {
            continue;
        }
        let license = value_string(item, "license").to_uppercase();
        let subtitle = if license.is_empty() {
            "Openverse".to_owned()
        } else {
            format!("Openverse \u{b7} {license}")
        };
        let thumbnail = value_string(item, "thumbnail");
        let preview = if thumbnail.is_empty() {
            download.as_str()
        } else {
            thumbnail.as_str()
        };
        if let Some(hit) = Hit::new("openverse", &title, &subtitle, preview, &download) {
            hits.push(hit);
        }
        if hits.len() >= limit {
            break;
        }
    }
    hits
}

// --- Simple Icons -----------------------------------------------------------------

fn search_simpleicons(query: &str, limit: usize, cache: &Path) -> Vec<Hit> {
    let query = clean_query(query);
    if !long_enough(query) {
        return Vec::new();
    }
    let wanted = query.to_lowercase();
    let wanted_slug = compact_alnum(&wanted);
    let mut scored: Vec<(u8, String, String, String)> = Vec::new();
    for item in get_catalog("simple-icons", SIMPLE_ICONS_CATALOG_URL, cache) {
        let title = value_string(&item, "title");
        let slug = value_string(&item, "slug");
        if title.is_empty() || !safe_segment(&slug) {
            continue;
        }
        let mut names = vec![title.to_lowercase(), slug.clone()];
        if let Some(aliases) = item
            .get("aliases")
            .and_then(|aliases| aliases.get("aka"))
            .and_then(Value::as_array)
        {
            names.extend(
                aliases
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|alias| alias.to_lowercase()),
            );
        }
        let score = if names.contains(&wanted) || wanted_slug == slug {
            0
        } else if names.iter().any(|name| name.starts_with(&wanted)) {
            1
        } else if names.iter().any(|name| name.contains(&wanted)) {
            2
        } else {
            continue;
        };
        let hex = value_string(&item, "hex");
        let hex = if hex.chars().all(|c| c.is_ascii_alphanumeric()) {
            hex
        } else {
            String::new()
        };
        scored.push((score, title, slug, hex));
    }
    scored.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });
    scored
        .into_iter()
        .take(clamp_limit(limit))
        .filter_map(|(_, title, slug, hex)| {
            let url = format!("https://cdn.jsdelivr.net/npm/simple-icons@latest/icons/{slug}.svg");
            let subtitle = if hex.is_empty() {
                "Simple Icons".to_owned()
            } else {
                format!("Simple Icons \u{b7} #{hex}")
            };
            Hit::new("simpleicons", &title, &subtitle, &url, &url)
        })
        .collect()
}

// --- Devicon ------------------------------------------------------------------------

fn search_devicon(query: &str, limit: usize, cache: &Path) -> Vec<Hit> {
    let query = clean_query(query);
    if !long_enough(query) {
        return Vec::new();
    }
    let wanted = compact_alnum(query);
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(u8, String, String)> = Vec::new();
    for item in get_catalog("devicon", DEVICON_CATALOG_URL, cache) {
        let name = value_string(&item, "name");
        if !safe_segment(&name) {
            continue;
        }
        let mut names = vec![name.clone()];
        names.extend(
            value_array(&item, "altnames")
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
        let compact: Vec<String> = names.iter().map(|name| compact_alnum(name)).collect();
        let score = if compact.contains(&wanted) {
            0
        } else if compact.iter().any(|name| name.starts_with(&wanted)) {
            1
        } else if compact.iter().any(|name| name.contains(&wanted)) {
            2
        } else {
            continue;
        };
        let versions: Vec<String> = item
            .get("versions")
            .and_then(|versions| versions.get("svg"))
            .and_then(Value::as_array)
            .map(|versions| {
                versions
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let version = ["original", "plain"]
            .iter()
            .find(|preferred| versions.iter().any(|version| version == *preferred))
            .map(|preferred| preferred.to_string())
            .or_else(|| versions.into_iter().next());
        if let Some(version) = version.filter(|version| safe_segment(version)) {
            scored.push((score, name, version));
        }
    }
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(clamp_limit(limit))
        .filter_map(|(_, name, version)| {
            let url = format!("https://cdn.jsdelivr.net/gh/devicons/devicon@latest/icons/{name}/{name}-{version}.svg");
            let title = title_case(&name.replace('-', " "));
            let subtitle = format!("Devicon \u{b7} {version}");
            Hit::new("devicon", &title, &subtitle, &url, &url)
        })
        .collect()
}

// --- Iconify ---------------------------------------------------------------------------

fn iconify_svg_url(icon_id: &str, height: u32) -> Option<String> {
    let (prefix, name) = icon_id.split_once(':')?;
    if prefix.is_empty() || name.is_empty() {
        return None;
    }
    Some(format!(
        "https://api.iconify.design/{}/{}.svg?height={height}",
        percent_encode(prefix),
        percent_encode(name)
    ))
}

fn search_iconify(query: &str, limit: usize) -> Vec<Hit> {
    let query = clean_query(query);
    if !long_enough(query) {
        return Vec::new();
    }
    let limit = clamp_limit(limit);
    let url = query_url(
        ICONIFY_SEARCH_URL,
        &[("query", query.to_owned()), ("limit", limit.to_string())],
    );
    // Shorter timeout than Apple: Iconify is a fallback and may be
    // unreachable on some networks, so do not make the user wait for it.
    let Some(data) = get_json(&url, 8, &[]) else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for icon_id in value_array(&data, "icons") {
        let Some(icon_id) = icon_id.as_str() else {
            continue;
        };
        let (Some(preview), Some(download)) =
            (iconify_svg_url(icon_id, 128), iconify_svg_url(icon_id, 512))
        else {
            continue;
        };
        let (prefix, name) = icon_id.split_once(':').unwrap_or(("", icon_id));
        let title = title_case(&name.replace(['-', '_'], " "));
        let title = if title.is_empty() {
            name
        } else {
            title.as_str()
        };
        if let Some(hit) = Hit::new("iconify", title, prefix, &preview, &download) {
            hits.push(hit);
        }
        if hits.len() >= limit {
            break;
        }
    }
    hits
}

// --- Exact-slug sources ------------------------------------------------------------------

fn search_by_slug(query: &str, provider: &str, base: &str, ext: &str) -> Vec<Hit> {
    let query = clean_query(query);
    if !long_enough(query) {
        return Vec::new();
    }
    for slug in slug_candidates(query) {
        let url = format!("{base}/{slug}.{ext}");
        if url_exists(&url, 4) {
            return Hit::new(provider, query, provider_label(provider), &url, &url)
                .into_iter()
                .collect();
        }
    }
    Vec::new()
}

fn search_selfhst(query: &str) -> Vec<Hit> {
    search_by_slug(query, "selfhst", SELF_HST_BASE, "png")
}

fn search_papirus(query: &str) -> Vec<Hit> {
    search_by_slug(query, "papirus", PAPIRUS_BASE, "svg")
}

// --- All providers -------------------------------------------------------------------------

/// Merge per-provider groups in provider order (best sources first),
/// deduplicated by download URL. Invalid hits are dropped here too, so
/// no provider can smuggle a non-http URL into the result.
fn merge_hits(groups: Vec<Vec<Hit>>) -> Vec<Hit> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut hits = Vec::new();
    for group in groups {
        for hit in group {
            if hit.title.trim().is_empty() || !valid_http_url(&hit.download_url) {
                continue;
            }
            if seen.insert(hit.download_url.clone()) {
                hits.push(hit);
            }
        }
    }
    hits
}

/// Search every provider in parallel; one failing never breaks the others.
///
/// `@author` (or a macosicons profile URL) returns that author's whole
/// pack, ignoring `limit`, exactly like the Python CLI. Otherwise
/// `limit` is the per-source cap, clamped to 1..=25. Parallel matters:
/// an unreachable provider would otherwise add its whole timeout to
/// every search.
pub fn search_all(query: &str, limit: usize, paths: &Paths) -> Result<Vec<Hit>, BoxError> {
    if let Some(author) = catalog::profile_author(query) {
        return Ok(author_pack(&author));
    }
    if !long_enough(query) {
        return Ok(Vec::new());
    }
    let limit = clamp_limit(limit);
    let query = clean_query(query).to_owned();
    let cache = paths.cache.clone();
    let mut handles: Vec<thread::JoinHandle<Vec<Hit>>> = Vec::new();
    handles.push(thread::spawn({
        let query = query.clone();
        move || search_macosicons(&query, limit)
    }));
    handles.push(thread::spawn({
        let query = query.clone();
        move || search_apple(&query, limit, true)
    }));
    handles.push(thread::spawn({
        let query = query.clone();
        move || search_papirus(&query)
    }));
    handles.push(thread::spawn({
        let query = query.clone();
        move || search_selfhst(&query)
    }));
    handles.push(thread::spawn({
        let query = query.clone();
        move || search_apple(&query, limit, false)
    }));
    handles.push(thread::spawn({
        let query = query.clone();
        move || search_snapcraft(&query, limit)
    }));
    handles.push(thread::spawn({
        let query = query.clone();
        move || search_flathub(&query, limit)
    }));
    handles.push(thread::spawn({
        let query = query.clone();
        move || search_dashboard(&query, limit)
    }));
    handles.push(thread::spawn({
        let query = query.clone();
        move || search_wikimedia(&query, limit)
    }));
    handles.push(thread::spawn({
        let query = query.clone();
        move || search_openverse(&query, limit)
    }));
    handles.push(thread::spawn({
        let query = query.clone();
        let cache = cache.clone();
        move || search_simpleicons(&query, limit, &cache)
    }));
    handles.push(thread::spawn({
        let query = query.clone();
        let cache = cache.clone();
        move || search_devicon(&query, limit, &cache)
    }));
    handles.push(thread::spawn({
        let query = query.clone();
        move || search_iconify(&query, limit)
    }));
    let groups = handles
        .into_iter()
        .map(|handle| handle.join().unwrap_or_default())
        .collect();
    Ok(merge_hits(groups))
}

// --- Download cache ---------------------------------------------------------------------------

fn is_nonempty_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && meta.len() > 0)
        .unwrap_or(false)
}

fn cached_download_path(url: &str, paths: &Paths) -> PathBuf {
    let without_query = url.trim().split(['?', '#']).next().unwrap_or("");
    // Match Python `Path(urlparse(url).path).suffix`: only the URL path
    // counts (never the host), trailing slashes are ignored, and a
    // leading-dot segment such as `.svg` has no suffix.
    let path = match without_query.split_once("://") {
        Some((_, rest)) => rest.find('/').map(|slash| &rest[slash..]).unwrap_or(""),
        None => without_query,
    };
    let segment = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let suffix = segment
        .rfind('.')
        .filter(|dot| *dot > 0)
        .map(|dot| segment[dot..].to_lowercase())
        .filter(|suffix| {
            matches!(
                suffix.as_str(),
                ".png" | ".svg" | ".icns" | ".jpg" | ".jpeg" | ".webp"
            )
        })
        .unwrap_or_else(|| ".png".to_owned());
    let digest = Sha256::digest(url.trim().as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    paths.cache.join(format!("{}{suffix}", &hex[..32]))
}

/// Download an icon into `paths.cache`, named by the first 32 hex chars
/// of the URL's sha256 plus its suffix, as in Python `core.download_url`.
/// Picking the same icon twice never downloads it twice.
pub fn download_url(url: &str, paths: &Paths) -> Result<PathBuf, BoxError> {
    let url = url.trim();
    if !valid_http_url(url) {
        return Err(format!("bad download url: {url}").into());
    }
    let dest = cached_download_path(url, paths);
    if is_nonempty_file(&dest) {
        return Ok(dest);
    }
    let data = run_curl(url, 30, MAX_DOWNLOAD_BYTES, &[], None, false)
        .ok_or_else(|| -> BoxError { format!("download failed: {url}").into() })?;
    if data.is_empty() {
        return Err("download failed: empty response".into());
    }
    if data.len() > MAX_DOWNLOAD_BYTES {
        return Err("download failed: file too large".into());
    }
    fs::create_dir_all(&paths.cache)?;
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let tmp = paths.cache.join(format!(
        ".iconize-download-{}-{counter}-{nanos}.tmp",
        std::process::id()
    ));
    let published = fs::write(&tmp, &data).and_then(|()| fs::rename(&tmp, &dest));
    if let Err(error) = published {
        let _ = fs::remove_file(&tmp);
        // Another download of the same URL may have won the race.
        if is_nonempty_file(&dest) {
            return Ok(dest);
        }
        return Err(Box::new(error));
    }
    Ok(dest)
}

/// Download a hit's full icon into the cache.
#[allow(dead_code)]
pub fn download_hit(hit: &Hit, paths: &Paths) -> Result<PathBuf, BoxError> {
    download_url(&hit.download_url, paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_paths() -> Paths {
        Paths {
            config: PathBuf::from("/tmp/iconize-test/config.json"),
            data: PathBuf::from("/tmp/iconize-test/data"),
            icons: PathBuf::from("/tmp/iconize-test/data/icons"),
            cache: PathBuf::from("/tmp/iconize-test/cache/downloads"),
            user_apps: PathBuf::from("/tmp/iconize-test/applications"),
            search_dirs: Vec::new(),
            theme_roots: Vec::new(),
        }
    }

    fn hit(provider: &str, title: &str, url: &str) -> Hit {
        Hit::new(provider, title, "sub", url, url).expect("valid hit")
    }

    #[test]
    fn merge_dedupes_by_download_url_and_keeps_provider_order() {
        let telegram = hit("macosicons", "Telegram", "https://example.com/t.png");
        let groups = vec![
            vec![
                telegram.clone(),
                hit("macosicons", "Discord", "https://example.com/d.png"),
            ],
            vec![
                hit("apple", "Telegram", "https://example.com/t.png"),
                hit("apple", "Signal", "https://example.com/s.png"),
            ],
            Vec::new(),
        ];
        let merged = merge_hits(groups);
        let titles: Vec<&str> = merged.iter().map(|hit| hit.title.as_str()).collect();
        assert_eq!(titles, ["Telegram", "Discord", "Signal"]);
        assert_eq!(merged[0], telegram);
    }

    #[test]
    fn non_http_urls_are_rejected() {
        for url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:image/png;base64,AAAA",
            "ftp://example.com/i.png",
            "//example.com/i.png",
            "https://",
            "https://exa mple.com/i.png",
            "https://user:pass@example.com/i.png",
            "https://example.com:99999/i.png",
            "",
        ] {
            assert!(!valid_http_url(url), "{url}");
            assert!(Hit::new("apple", "X", "", url, url).is_none(), "{url}");
            assert!(download_url(url, &test_paths()).is_err(), "{url}");
        }
        assert!(valid_http_url("https://example.com/i.png?height=512"));
        assert!(valid_http_url("http://localhost:8080/i.svg"));
        // A bad preview falls back to the download URL instead of dropping the hit.
        let fallback = Hit::new(
            "apple",
            "X",
            "",
            "file:///etc/passwd",
            "https://example.com/i.png",
        )
        .expect("hit");
        assert_eq!(fallback.preview_url, "https://example.com/i.png");
    }

    #[test]
    fn download_cache_path_matches_python_naming() {
        let paths = test_paths();
        let cached = cached_download_path("https://example.com/icon.PNG?v=2", &paths);
        let name = cached.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name.len(), 36);
        assert!(name.ends_with(".png"));
        assert!(name[..32]
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_eq!(
            cached,
            cached_download_path("https://example.com/icon.PNG?v=2", &paths)
        );
        assert!(cached_download_path("https://example.com/icon", &paths)
            .to_string_lossy()
            .ends_with(".png"));
        assert!(cached_download_path(
            "https://api.iconify.design/logos/firefox.svg?height=512",
            &paths
        )
        .to_string_lossy()
        .ends_with(".svg"));
    }

    #[test]
    fn apple_artwork_is_forced_to_1024_png() {
        assert_eq!(
            apple_artwork_1024("https://example.com/a/512x512bb.jpg"),
            "https://example.com/a/1024x1024bb.png"
        );
        assert_eq!(
            apple_artwork_1024("https://example.com/a/100x100bb.png"),
            "https://example.com/a/1024x1024bb.png"
        );
        assert_eq!(
            apple_artwork_1024("https://example.com/a/icon.png"),
            "https://example.com/a/icon.png"
        );
    }

    #[test]
    fn slug_and_title_helpers_match_python() {
        assert_eq!(
            slug_candidates("Visual Studio Code"),
            ["visual-studio-code", "visualstudiocode"]
        );
        assert_eq!(slug_candidates("Telegram"), ["telegram"]);
        assert!(title_matches("telegram", "File:Telegram logo"));
        assert!(!title_matches("telegram", "Random cat"));
        assert!(title_matches("a", "anything"));
    }

    #[test]
    fn profile_parsing_filters_author_and_hosts() {
        let rows = json!([
            {"appName": 1, "usersName": 2, "approved": 3, "isHidden": 4, "highResPngUrl": 5, "lowResPngUrl": 6},
            "App", "alice", true, false,
            "https://s3-new.macosicons.com/a.png", "https://s3-new.macosicons.com/b.png"
        ]);
        let page = format!("<script id=\"__NUXT_DATA__\">{rows}</script>");
        assert_eq!(parse_profile(&page, "alice").len(), 1);
        assert!(parse_profile(&page, "bob").is_empty());
        assert!(parse_profile("no script here", "alice").is_empty());
        assert!(
            parse_profile("<script id=\"__NUXT_DATA__\">not json</script>", "alice").is_empty()
        );
    }

    #[test]
    fn short_queries_search_nothing() {
        let paths = test_paths();
        assert!(search_all("", 12, &paths).expect("ok").is_empty());
        assert!(search_all(" x ", 12, &paths).expect("ok").is_empty());
        assert!(search_apple("a", 12, false).is_empty());
        assert!(search_iconify("", 12).is_empty());
    }

    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            loop {
                let path = std::env::temp_dir().join(format!(
                    "iconize-providers-test-{label}-{}-{}",
                    std::process::id(),
                    COUNTER.fetch_add(1, Ordering::Relaxed)
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("failed to create temp dir: {error}"),
                }
            }
        }

        fn join(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn catalog_publish_does_not_follow_predictable_temp_symlink() {
        let dir = TempDir::new("catalog-publish");
        let cache = dir.join("cache");
        fs::create_dir_all(&cache).unwrap();
        let victim = dir.join("victim.txt");
        fs::write(&victim, b"keep").unwrap();
        // The old implementation wrote through exactly this predictable
        // name with `fs::write`, following the symlink into `victim`.
        let predictable = cache.join(format!(
            ".catalog-simple-icons-{}-0.tmp",
            std::process::id()
        ));
        symlink(&victim, &predictable).unwrap();
        let disk = cache.join("catalog-simple-icons.json");
        let raw: &[u8] = br#"[{"title":"Telegram"}]"#;

        let items = catalog_after_fetch(&disk, Some(raw));

        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["title"], "Telegram");
        assert_eq!(fs::read(&disk).unwrap().as_slice(), raw);
        assert_eq!(
            fs::metadata(&disk).unwrap().permissions().mode() & 0o7777,
            0o644
        );
        assert_eq!(fs::read(&victim).unwrap().as_slice(), b"keep".as_slice());
        assert!(fs::symlink_metadata(&predictable)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn stale_catalog_survives_network_error() {
        let dir = TempDir::new("catalog-stale");
        let cache = dir.join("cache");
        fs::create_dir_all(&cache).unwrap();
        let disk = cache.join("catalog-simple-icons.json");
        let stale: &[u8] = br#"[{"title":"Stale"}]"#;
        fs::write(&disk, stale).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&disk)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(CATALOG_TTL_SECS + 60))
            .unwrap();

        // An invalid URL fails in `run_curl` before any network access,
        // which exercises the same path as a transport error.
        let items = get_catalog("simple-icons", "not-a-url", &cache);

        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["title"], "Stale");
        assert_eq!(fs::read(&disk).unwrap().as_slice(), stale);
    }

    #[test]
    fn empty_or_broken_catalog_response_keeps_good_cache() {
        let dir = TempDir::new("catalog-empty");
        let disk = dir.join("catalog-simple-icons.json");
        let stale: &[u8] = br#"[{"title":"Stale"}]"#;
        fs::write(&disk, stale).unwrap();
        let responses: [&[u8]; 4] = [b"", b"[]", br#"{"icons":[]}"#, b"{"];
        for response in responses {
            let items = catalog_after_fetch(&disk, Some(response));
            assert_eq!(items.len(), 1, "response {response:?}");
            assert_eq!(items[0]["title"], "Stale");
            assert_eq!(fs::read(&disk).unwrap().as_slice(), stale);
        }
    }

    #[test]
    fn catalog_publish_failure_uses_concurrent_cache() {
        let dir = TempDir::new("catalog-race");
        let cache = dir.join("cache");
        fs::create_dir_all(&cache).unwrap();
        let disk = cache.join("catalog-simple-icons.json");
        let concurrent: &[u8] = br#"[{"title":"Concurrent"}]"#;
        fs::write(&disk, concurrent).unwrap();
        // A read-only cache directory makes `publish` fail to create its
        // temporary file, as if a concurrent process had already won.
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o555)).unwrap();
        if fs::write(cache.join("probe"), b"x").is_ok() {
            // Running with privileges that ignore directory permissions;
            // publication cannot be forced to fail this way.
            let _ = fs::remove_file(cache.join("probe"));
            fs::set_permissions(&cache, fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }
        let fetched: &[u8] = br#"[{"title":"Fetched"}]"#;
        let items = catalog_after_fetch(&disk, Some(fetched));
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["title"], "Concurrent");
        assert_eq!(fs::read(&disk).unwrap().as_slice(), concurrent);
    }

    #[test]
    fn identical_catalog_response_refreshes_ttl() {
        let dir = TempDir::new("catalog-identical");
        let disk = dir.join("catalog-simple-icons.json");
        let raw: &[u8] = br#"[{"title":"Telegram"}]"#;
        fs::write(&disk, raw).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&disk)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(CATALOG_TTL_SECS + 60))
            .unwrap();

        let items = catalog_after_fetch(&disk, Some(raw));

        assert_eq!(items.len(), 1);
        let age = fs::metadata(&disk)
            .unwrap()
            .modified()
            .unwrap()
            .elapsed()
            .unwrap();
        assert!(
            age < Duration::from_secs(60),
            "mtime not refreshed: {age:?}"
        );
    }
}
