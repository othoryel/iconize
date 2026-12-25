//! Core logic for Iconize, ported from `iconize/core.py`.
//!
//! An override is stored in Iconize's own JSON config and mirrored into a
//! user `.desktop` entry under `~/.local/share/applications/`. A user entry
//! shadows the system entry for every consumer of desktop entries (dock,
//! launcher, search), so the custom icon applies everywhere without
//! patching the shell.
//!
//! Scaling is expressed by rendering the chosen icon onto a transparent
//! canvas: a scale below 1.0 leaves padding (the icon looks smaller), a
//! scale above 1.0 fills more of the canvas, and zoom past 200% crops
//! around the centre of the canvas.
//!
//! Data compatibility with the Python implementation is preserved: the same
//! config layout, the same managed marker, the same snapshot naming, the
//! same download-cache naming and the same `:v2:` render-hash algorithm.
//! Obvious Python bugs are fixed instead of copied: theme-icon lookup is
//! deterministic, scale and URL inputs are validated, every file write is
//! atomic through `config::publish`, and a corrupt config is reported by
//! `load_config` instead of being silently replaced (callers must load
//! before they save, so nothing here overwrites a damaged config).

use crate::config::{
    map_get_string, map_remove, map_section_mut, map_set_string, publish, BoxError, Config,
};
use image::{imageops::FilterType, ImageFormat, Rgba, RgbaImage};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{Cursor, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

pub const MARKER: &str = "# Managed by Iconize:";
pub const APP_NAME: &str = "iconize";
pub const CANVAS: u32 = 1024;
pub const BASE: u32 = 512;
pub const MAX_SCALE: f64 = 3.0;
pub const MIN_SCALE: f64 = 0.5;

const MAX_DOWNLOAD_BYTES: u64 = 10 * 1024 * 1024;
const OLD_RENDER_AGE_SECS: u64 = 86_400;

/// Every filesystem location the core needs. Built once from the
/// environment by [`Paths::from_env`]; tests construct it directly with
/// fake roots so nothing touches the real home directory.
#[derive(Clone, Debug, Default)]
pub struct Paths {
    /// `~/.config/iconize/config.json` (XDG_CONFIG_HOME aware).
    pub config: PathBuf,
    /// `~/.local/share/iconize` (XDG_DATA_HOME aware).
    pub data: PathBuf,
    /// Rendered override icons, `data/icons`.
    pub icons: PathBuf,
    /// Downloaded icon cache, `~/.cache/iconize/downloads`.
    pub cache: PathBuf,
    /// User desktop entries, `~/.local/share/applications`.
    pub user_apps: PathBuf,
    /// System desktop-entry directories, in priority order.
    pub search_dirs: Vec<PathBuf>,
    /// Icon-theme roots searched for bare theme icon names.
    pub theme_roots: Vec<PathBuf>,
}

impl Paths {
    pub fn from_env() -> Self {
        let home = home_dir();
        let config_home = xdg_dir("XDG_CONFIG_HOME", &[".config"], &home);
        let data_home = xdg_dir("XDG_DATA_HOME", &[".local", "share"], &home);
        let cache_home = xdg_dir("XDG_CACHE_HOME", &[".cache"], &home);
        let data = data_home.join(APP_NAME);
        Paths {
            config: config_home.join(APP_NAME).join("config.json"),
            icons: data.join("icons"),
            data,
            cache: cache_home.join(APP_NAME).join("downloads"),
            user_apps: data_home.join("applications"),
            search_dirs: search_dirs_from_env(&home),
            theme_roots: vec![
                home.join(".local/share/icons"),
                home.join(".icons"),
                PathBuf::from("/usr/share/icons"),
                PathBuf::from("/usr/share/pixmaps"),
            ],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopApp {
    pub app_id: String,
    pub name: String,
    pub icon: String,
    pub path: String,
    pub original_icon: String,
    pub managed: bool,
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn home_dir() -> PathBuf {
    dirs::home_dir()
        .or_else(|| env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_default()
}

fn expand_user_str(value: &str) -> PathBuf {
    if value == "~" {
        home_dir()
    } else if let Some(rest) = value.strip_prefix("~/") {
        home_dir().join(rest)
    } else {
        PathBuf::from(value)
    }
}

fn xdg_dir(env_name: &str, fallback: &[&str], home: &Path) -> PathBuf {
    let value = env::var(env_name).unwrap_or_default();
    let value = value.trim();
    if !value.is_empty() {
        return expand_user_str(value);
    }
    let mut path = home.to_path_buf();
    for part in fallback {
        path.push(part);
    }
    path
}

fn search_dirs_from_env(home: &Path) -> Vec<PathBuf> {
    let override_dirs = env::var("APP_ICON_SWITCHER_SEARCH_DIRS").unwrap_or_default();
    let override_dirs = override_dirs.trim();
    if !override_dirs.is_empty() {
        return override_dirs
            .split(':')
            .filter(|part| !part.is_empty())
            .map(expand_user_str)
            .collect();
    }
    let mut dirs = Vec::new();
    let data_dirs =
        env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".to_owned());
    for part in data_dirs.split(':') {
        if !part.is_empty() {
            dirs.push(PathBuf::from(part).join("applications"));
        }
    }
    dirs.push(home.join(".local/share/flatpak/exports/share/applications"));
    dirs.push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
    dirs.push(PathBuf::from("/var/lib/snapd/desktop/applications"));
    dirs.push(home.join(".nix-profile/share/applications"));
    dirs.push(PathBuf::from("/run/current-system/sw/share/applications"));
    let mut seen = HashSet::new();
    dirs.retain(|dir| seen.insert(dir.clone()));
    dirs
}

fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir().unwrap_or_default().join(path)
    }
}

fn canonical_or_absolute(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| absolute_path(path))
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn sanitize(app_id: &str) -> String {
    app_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn file_name_string(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn desktop_stem(file_name: &str) -> &str {
    file_name.strip_suffix(".desktop").unwrap_or(file_name)
}

fn extension_lower(path: &Path) -> String {
    path.extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))
        .unwrap_or_default()
}

fn mode_of(path: &Path) -> u32 {
    fs::metadata(path)
        .map(|meta| meta.permissions().mode() & 0o777)
        .unwrap_or(0o644)
}

fn sorted_desktop_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| file_name_string(path).ends_with(".desktop"))
            .collect(),
        Err(_) => Vec::new(),
    };
    files.sort_by(|a, b| {
        let (a, b) = (file_name_string(a), file_name_string(b));
        a.to_lowercase()
            .cmp(&b.to_lowercase())
            .then_with(|| a.cmp(&b))
    });
    files
}

fn is_managed(path: &Path) -> bool {
    match fs::read(path) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            text.lines()
                .next()
                .is_some_and(|line| line.starts_with(MARKER))
        }
        Err(_) => false,
    }
}

fn is_render(path: &Path, paths: &Paths) -> bool {
    if extension_lower(path) != ".png" {
        return false;
    }
    match path.parent() {
        Some(parent) => canonical_or_absolute(parent) == canonical_or_absolute(&paths.icons),
        None => false,
    }
}

fn is_url(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

// ---------------------------------------------------------------------------
// Config access helpers (case-insensitive keys, like Python's config_value)
// ---------------------------------------------------------------------------

fn map_actual_key(map: &Map<String, Value>, key: &str) -> Option<String> {
    if map.contains_key(key) {
        return Some(key.to_owned());
    }
    let wanted = key.to_lowercase();
    map.keys()
        .find(|name| name.to_lowercase() == wanted)
        .cloned()
}

fn nested_string(map: &Map<String, Value>, section: &str, key: &str) -> Option<String> {
    map_get_string(map, section, key)
}

fn section_string(config: &Config, section: &str, key: &str) -> Option<String> {
    config.get_string(section, key)
}

fn parse_scale_value(value: Option<&Value>) -> f64 {
    let parsed = match value {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) => text.trim().parse::<f64>().ok(),
        _ => None,
    };
    match parsed {
        Some(scale) if scale.is_finite() && scale > 0.0 => scale,
        _ => 1.0,
    }
}

fn map_scale(map: &Map<String, Value>, section: &str, key: &str) -> f64 {
    let section_map = map.get(section).and_then(Value::as_object);
    let value = section_map.and_then(|section_map| {
        map_actual_key(section_map, key).and_then(|actual| section_map.get(&actual))
    });
    parse_scale_value(value)
}

fn config_scale(config: &Config, section: &str, key: &str) -> f64 {
    let section_map = config.section(section);
    let value = section_map.and_then(|section_map| {
        map_actual_key(section_map, key).and_then(|actual| section_map.get(&actual))
    });
    parse_scale_value(value)
}

fn sorted_string_entries(map: &Map<String, Value>) -> Vec<(String, String)> {
    let mut entries: Vec<(String, String)> = map
        .iter()
        .filter_map(|(key, value)| value.as_str().map(|text| (key.clone(), text.to_owned())))
        .collect();
    entries.sort_by(|a, b| {
        a.0.to_lowercase()
            .cmp(&b.0.to_lowercase())
            .then_with(|| a.0.cmp(&b.0))
    });
    entries
}

fn section_entries(config: &Config, section: &str) -> Vec<(String, String)> {
    config
        .section(section)
        .map(sorted_string_entries)
        .unwrap_or_default()
}

fn nested_entries(map: &Map<String, Value>, section: &str) -> Vec<(String, String)> {
    map.get(section)
        .and_then(Value::as_object)
        .map(sorted_string_entries)
        .unwrap_or_default()
}

pub fn load_config(paths: &Paths) -> Result<Config, BoxError> {
    // A missing file yields defaults inside the config module; a corrupt
    // file is an error there, so callers never overwrite it by saving a
    // fresh config over the top.
    Config::load_from(&paths.config)
}

thread_local! {
    /// Depth of nested history suppression on this thread. While it is
    /// non-zero, `save_config` only writes the config: the outermost
    /// recorded operation (or an explicit library restore) owns the single
    /// history entry for the whole transition.
    static HISTORY_SUPPRESSION: Cell<usize> = const { Cell::new(0) };
}

struct HistorySuppressionGuard;

impl HistorySuppressionGuard {
    fn new() -> Self {
        HISTORY_SUPPRESSION.with(|depth| depth.set(depth.get() + 1));
        Self
    }
}

impl Drop for HistorySuppressionGuard {
    fn drop(&mut self) {
        HISTORY_SUPPRESSION.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

fn history_suppressed() -> bool {
    HISTORY_SUPPRESSION.with(|depth| depth.get() > 0)
}

/// Run `operation` without recording history for any config save inside it.
/// Used by library restores, which record (or deliberately do not record,
/// for undo) the transition themselves exactly once.
pub(crate) fn with_history_suppressed<T>(operation: impl FnOnce() -> T) -> T {
    let _guard = HistorySuppressionGuard::new();
    operation()
}

/// Run one logical mutation and record exactly one history entry for the
/// whole transition, however many times it saves the config internally
/// (for example `set_override` followed by `sync`, or a GUI batch over
/// many apps). Nested recorded operations collapse into the outermost one.
///
/// The previous state is prepared (its assets pinned) before the operation
/// runs, so a preparation failure leaves the config untouched. After the
/// operation, the transition is committed best-effort: the config is
/// already saved by then, so a history failure is a warning, not a reason
/// to report the mutation itself as failed. The entry is committed even
/// when the operation returns an error after partially changing the
/// config, so undo can still revert what actually happened.
pub(crate) fn with_recorded_history<T>(
    paths: &Paths,
    operation: impl FnOnce() -> T,
) -> Result<T, BoxError> {
    if history_suppressed() {
        return Ok(operation());
    }
    let previous = load_config(paths)?;
    let prepared = crate::history::prepare_before(&paths.data, &previous)?;
    let outcome = with_history_suppressed(operation);
    match load_config(paths) {
        Ok(current) => match crate::history::commit_transition(&paths.data, prepared, &current) {
            Ok(true) => {}
            Ok(false) => {
                if let Err(error) = crate::history::refresh_marker(&paths.data, &current) {
                    eprintln!("warning: could not refresh history marker: {error}");
                }
            }
            Err(error) => {
                eprintln!("warning: config saved, but history was not recorded: {error}");
            }
        },
        Err(error) => {
            eprintln!("warning: config saved, but history was not recorded: {error}");
        }
    }
    Ok(outcome)
}

pub fn save_config(config: &Config, paths: &Paths) -> Result<(), BoxError> {
    // Never silently replace a damaged config, even if a caller built a
    // fresh Config instead of loading first. A missing file loads as
    // defaults and is fine to create. The loaded copy is also the
    // previous state for the history entry.
    let previous = Config::load_from(&paths.config)?;
    if history_suppressed() {
        return config.save_to(&paths.config);
    }
    if crate::history::state_of(&previous) == crate::history::state_of(config) {
        // No icon state changed (a no-op save, or a palette-only change:
        // palette is not part of history state). Save and quietly point
        // the history marker at the current state.
        config.save_to(&paths.config)?;
        if let Err(error) = crate::history::refresh_marker(&paths.data, config) {
            eprintln!("warning: could not refresh history marker: {error}");
        }
        return Ok(());
    }
    // Pin the previous state's assets before touching the config, so a
    // preparation failure cannot leave a changed config with no way back.
    let prepared = crate::history::prepare_before(&paths.data, &previous)?;
    config.save_to(&paths.config)?;
    if let Err(error) = crate::history::commit_transition(&paths.data, prepared, config) {
        eprintln!("warning: config saved, but history was not recorded: {error}");
    }
    Ok(())
}

pub fn normalize_scale(value: f64) -> Result<f64, BoxError> {
    if !value.is_finite() || value <= 0.0 {
        return Err("Масштаб должен быть положительным числом".into());
    }
    let clamped = value.clamp(MIN_SCALE, MAX_SCALE);
    Ok((clamped * 100.0).round() / 100.0)
}

// ---------------------------------------------------------------------------
// Desktop entries: parsing, listing, finding
// ---------------------------------------------------------------------------

fn parse_desktop(path: &Path) -> Option<DesktopApp> {
    let bytes = fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let managed = text.starts_with(MARKER);
    let mut fields: HashMap<String, String> = HashMap::new();
    let mut in_main = false;
    for line in text.lines() {
        let stripped = line.trim();
        if stripped.starts_with('[') {
            in_main = stripped == "[Desktop Entry]";
            continue;
        }
        if in_main {
            if let Some((key, value)) = line.split_once('=') {
                fields
                    .entry(key.trim().to_owned())
                    .or_insert_with(|| value.trim().to_owned());
            }
        }
    }
    if fields
        .get("Type")
        .map(String::as_str)
        .unwrap_or("Application")
        != "Application"
    {
        return None;
    }
    if fields
        .get("Hidden")
        .is_some_and(|value| value.eq_ignore_ascii_case("true"))
    {
        return None;
    }
    // A launcher can hide from the app menu while still representing a
    // dock window; StartupWMClass is what ties it to that window.
    let no_display = fields
        .get("NoDisplay")
        .is_some_and(|value| value.eq_ignore_ascii_case("true"));
    let has_wm_class = fields
        .get("StartupWMClass")
        .is_some_and(|value| !value.is_empty());
    if no_display && !has_wm_class {
        return None;
    }
    let file_name = file_name_string(path);
    let app_id = desktop_stem(&file_name).to_owned();
    let name = fields
        .get("Name")
        .filter(|name| !name.is_empty())
        .cloned()
        .unwrap_or_else(|| app_id.clone());
    let icon = fields.get("Icon").cloned().unwrap_or_default();
    Some(DesktopApp {
        app_id,
        name,
        original_icon: icon.clone(),
        icon,
        path: path.to_string_lossy().into_owned(),
        managed,
    })
}

pub fn list_apps(paths: &Paths) -> Vec<DesktopApp> {
    let mut entries: Vec<DesktopApp> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for directory in &paths.search_dirs {
        for path in sorted_desktop_files(directory) {
            if let Some(app) = parse_desktop(&path) {
                let key = file_name_string(&path).to_lowercase();
                if let std::collections::hash_map::Entry::Vacant(slot) = index.entry(key) {
                    slot.insert(entries.len());
                    entries.push(app);
                }
            }
        }
    }
    for path in sorted_desktop_files(&paths.user_apps) {
        let Some(app) = parse_desktop(&path) else {
            continue;
        };
        let key = file_name_string(&path).to_lowercase();
        let position = if app.managed && index.contains_key(&key) {
            let position = index[&key];
            entries[position].managed = true;
            entries[position].path = app.path.clone();
            entries[position].icon = app.icon.clone();
            position
        } else if let Some(&position) = index.get(&key) {
            entries[position] = app.clone();
            position
        } else {
            index.insert(key, entries.len());
            entries.push(app.clone());
            entries.len() - 1
        };
        if app.managed {
            // The user launcher may be the only original, as with AppImages.
            let backup = paths
                .data
                .join("desktop-originals")
                .join(file_name_string(&path));
            if let Some(original) = parse_desktop(&backup) {
                entries[position].original_icon = original.icon;
            }
        }
    }
    entries.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.app_id.to_lowercase().cmp(&b.app_id.to_lowercase()))
    });
    entries
}

fn candidates(file_name: &str) -> HashSet<String> {
    let stem = desktop_stem(file_name);
    let last = stem.rsplit('.').next().unwrap_or(stem);
    [file_name, stem, last]
        .into_iter()
        .map(|value| value.to_lowercase())
        .collect()
}

pub fn find_source(key: &str, paths: &Paths) -> Option<PathBuf> {
    let wanted = key.trim().to_lowercase();
    if wanted.is_empty() {
        return None;
    }
    let dirs: Vec<&PathBuf> = std::iter::once(&paths.user_apps)
        .chain(paths.search_dirs.iter())
        .collect();
    // Exact desktop-id matches win over suffix matches, and unmanaged
    // entries win over our own managed copies, in both passes.
    for exact in [true, false] {
        for allow_managed in [false, true] {
            for directory in &dirs {
                for path in sorted_desktop_files(directory) {
                    let file_name = file_name_string(&path);
                    let matches = if exact {
                        desktop_stem(&file_name).to_lowercase() == wanted
                    } else {
                        candidates(&file_name).contains(&wanted)
                    };
                    if matches && (allow_managed || !is_managed(&path)) {
                        return Some(path);
                    }
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Downloading icon URLs into the cache
// ---------------------------------------------------------------------------

pub fn download_path(url: &str, paths: &Paths) -> PathBuf {
    // Python hashes the trimmed URL and takes the suffix from
    // Path(urlparse(url).path).suffix, so the authority is never mistaken
    // for a file name: https://example.svg has no suffix, a hidden
    // segment such as /.svg has none either, while /icon.svg/ keeps .svg.
    let url = url.trim();
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let path_part = match without_query.split_once("://") {
        Some((_, rest)) => match rest.find('/') {
            Some(slash) => &rest[slash..],
            None => "",
        },
        None => match without_query.strip_prefix("//") {
            Some(rest) => match rest.find('/') {
                Some(slash) => &rest[slash..],
                None => "",
            },
            None => without_query,
        },
    };
    let suffix = Path::new(path_part)
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))
        .filter(|suffix| {
            matches!(
                suffix.as_str(),
                ".png" | ".svg" | ".icns" | ".jpg" | ".jpeg" | ".webp"
            )
        })
        .unwrap_or_else(|| ".png".to_owned());
    let hash = sha256_hex(url.as_bytes());
    paths.cache.join(format!("{}{}", &hash[..32], suffix))
}

/// Only plain http(s) URLs with a real host may reach curl or the cache,
/// at least as strictly as `valid_http_url` in providers.rs. Userinfo is
/// rejected so credentials can never leak into a request, a cache key or
/// a log line.
fn validate_download_url(url: &str) -> Result<(), BoxError> {
    let url = url.trim();
    let bad = || -> BoxError { format!("bad download url: {url}").into() };
    if url.is_empty()
        || url.contains('\\')
        || url.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '"' | '<' | '>' | '`' | '{' | '}' | '|' | '^')
        })
    {
        return Err(bad());
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(bad());
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(bad());
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err(bad());
    }
    // Split host and optional port. A bracketed host is an IPv6 literal:
    // hex digits, colons and dots only, with a mandatory colon inside the
    // brackets, a syntactically valid address, and nothing after the
    // closing bracket except an optional :port.
    let (host, port, bracketed) = if let Some(inner) = authority.strip_prefix('[') {
        let Some((host, tail)) = inner.split_once(']') else {
            return Err(bad());
        };
        if host.is_empty()
            || !host.contains(':')
            || !host
                .chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'))
            || host.parse::<std::net::Ipv6Addr>().is_err()
        {
            return Err(bad());
        }
        match tail.strip_prefix(':') {
            Some(port) => (host, Some(port), true),
            None if tail.is_empty() => (host, None, true),
            None => return Err(bad()),
        }
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port), false),
            None => (authority, None, false),
        }
    };
    // A colon in an ordinary host means a second port separator or a bare
    // IPv6 address without brackets; neither may reach curl.
    if !bracketed
        && (host.is_empty()
            || host.contains(':')
            || !host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')))
    {
        return Err(bad());
    }
    if let Some(port) = port {
        // Digits only, so a leading '+' that u32 parsing would accept is
        // still rejected, and the value must be a real TCP port.
        let valid_port = !port.is_empty()
            && port.chars().all(|c| c.is_ascii_digit())
            && port
                .parse::<u32>()
                .map(|port| (1..=65535).contains(&port))
                .unwrap_or(false);
        if !valid_port {
            return Err(bad());
        }
    }
    Ok(())
}

fn curl_download_args(url: &str) -> Vec<String> {
    // -q ignores the user's curl config, --globoff keeps [] and {} in the
    // URL literal instead of expanding them into several requests, and
    // the protocol restrictions apply to the initial request and to
    // every redirect. The URL goes after -- as its own argument, never
    // through a shell.
    vec![
        "-q".into(),
        "--globoff".into(),
        "--fail".into(),
        "--location".into(),
        "--max-redirs".into(),
        "5".into(),
        "--proto".into(),
        "=http,https".into(),
        "--proto-redir".into(),
        "=http,https".into(),
        "--connect-timeout".into(),
        "10".into(),
        "--max-time".into(),
        "30".into(),
        "--max-filesize".into(),
        MAX_DOWNLOAD_BYTES.to_string(),
        "--silent".into(),
        "--show-error".into(),
        "--user-agent".into(),
        "iconize/1.0".into(),
        "--".into(),
        url.to_owned(),
    ]
}

/// Drain a pipe to EOF, keeping only the first `keep` bytes, so a chatty
/// child can neither block on a full pipe nor grow memory without bound.
fn drain_capped(mut reader: impl Read, keep: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                if kept.len() < keep {
                    let take = (keep - kept.len()).min(count);
                    if let Some(part) = chunk.get(..take) {
                        kept.extend_from_slice(part);
                    }
                }
            }
        }
    }
    kept
}

pub fn download_url(url: &str, paths: &Paths) -> Result<PathBuf, BoxError> {
    let url = url.trim();
    validate_download_url(url)?;
    let dest = download_path(url, paths);
    if dest.is_file() && fs::metadata(&dest).map(|meta| meta.len()).unwrap_or(0) > 0 {
        return Ok(dest);
    }
    // System curl without a shell. Stdout is read with a hard cap of
    // limit + 1 bytes instead of buffering the whole body through
    // Command::output, and curl is killed as soon as the cap is passed,
    // so an oversized or endless response cannot exhaust memory even if
    // --max-filesize is not honoured by the server. The body is then
    // published atomically, so no predictable temporary path is written.
    let mut child = match Command::new("curl")
        .args(curl_download_args(url))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return Err(format!("download failed: {error}").into()),
    };
    let stderr_thread = child
        .stderr
        .take()
        .map(|stderr| thread::spawn(move || drain_capped(stderr, 8192)));
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        if let Some(handle) = stderr_thread {
            let _ = handle.join();
        }
        return Err("download failed: curl stdout unavailable".into());
    };
    let mut data = Vec::new();
    let read_result = stdout
        .by_ref()
        .take(MAX_DOWNLOAD_BYTES + 1)
        .read_to_end(&mut data);
    if data.len() as u64 > MAX_DOWNLOAD_BYTES {
        let _ = child.kill();
        let _ = child.wait();
        if let Some(handle) = stderr_thread {
            let _ = handle.join();
        }
        return Err("download failed: file too large".into());
    }
    if let Err(error) = read_result {
        let _ = child.kill();
        let _ = child.wait();
        if let Some(handle) = stderr_thread {
            let _ = handle.join();
        }
        return Err(format!("download failed: {error}").into());
    }
    let status = match child.wait() {
        Ok(status) => status,
        Err(error) => {
            if let Some(handle) = stderr_thread {
                let _ = handle.join();
            }
            return Err(format!("download failed: {error}").into());
        }
    };
    let stderr = stderr_thread
        .map(|handle| handle.join().unwrap_or_default())
        .unwrap_or_default();
    if !status.success() {
        // Exit code 63 is curl's --max-filesize refusal; report it as the
        // size problem it is instead of a generic download failure.
        if status.code() == Some(63) {
            return Err("download failed: file too large".into());
        }
        let stderr = String::from_utf8_lossy(&stderr);
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            format!("download failed: {status}").into()
        } else {
            format!("download failed: {detail}").into()
        });
    }
    if data.is_empty() {
        return Err("download failed: empty response".into());
    }
    if data.len() as u64 > MAX_DOWNLOAD_BYTES {
        return Err("download failed: file too large".into());
    }
    publish(&dest, &data, 0o644)?;
    Ok(dest)
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn pixbuf_pixels_to_rgba(
    width: i32,
    height: i32,
    rowstride: i32,
    n_channels: i32,
    has_alpha: bool,
    bits_per_sample: i32,
    pixels: &[u8],
) -> Result<RgbaImage, BoxError> {
    if width <= 0 || height <= 0 {
        return Err(
            format!("Некорректные размеры изображения gdk-pixbuf: {width}x{height}").into(),
        );
    }
    if bits_per_sample != 8 {
        return Err(
            format!("Неподдерживаемая глубина цвета gdk-pixbuf: {bits_per_sample} бит").into(),
        );
    }
    let expected_alpha = match n_channels {
        3 => false,
        4 => true,
        _ => return Err(format!("Неподдерживаемое число каналов gdk-pixbuf: {n_channels}").into()),
    };
    if has_alpha != expected_alpha {
        return Err("Несогласованные каналы и alpha в изображении gdk-pixbuf".into());
    }

    let invalid_size =
        || -> BoxError { "Слишком большое изображение gdk-pixbuf".into() };
    let width_usize = usize::try_from(width).map_err(|_| invalid_size())?;
    let height_usize = usize::try_from(height).map_err(|_| invalid_size())?;
    let rowstride_usize = usize::try_from(rowstride).map_err(|_| -> BoxError {
        format!("Некорректный rowstride gdk-pixbuf: {rowstride}").into()
    })?;
    let channels = usize::try_from(n_channels).map_err(|_| invalid_size())?;
    let row_bytes = width_usize.checked_mul(channels).ok_or_else(invalid_size)?;
    if rowstride_usize < row_bytes {
        return Err(format!(
            "Некорректный rowstride gdk-pixbuf: {rowstride} при ширине строки {row_bytes}"
        )
        .into());
    }
    let required = rowstride_usize
        .checked_mul(height_usize - 1)
        .and_then(|bytes| bytes.checked_add(row_bytes))
        .ok_or_else(invalid_size)?;
    if pixels.len() < required {
        return Err(format!(
            "Обрезанные данные пикселей gdk-pixbuf: нужно {required} байт, доступно {}",
            pixels.len()
        )
        .into());
    }
    let output_len = width_usize
        .checked_mul(height_usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(invalid_size)?;
    let mut output = Vec::new();
    output
        .try_reserve_exact(output_len)
        .map_err(|error| -> BoxError {
            format!("Не удалось выделить память для изображения gdk-pixbuf: {error}").into()
        })?;

    for y in 0..height_usize {
        let row_start = y.checked_mul(rowstride_usize).ok_or_else(invalid_size)?;
        let row_end = row_start.checked_add(row_bytes).ok_or_else(invalid_size)?;
        let row = pixels.get(row_start..row_end).ok_or_else(|| -> BoxError {
            "Обрезанные данные пикселей gdk-pixbuf".into()
        })?;
        for x in 0..width_usize {
            let pixel_start = x.checked_mul(channels).ok_or_else(invalid_size)?;
            let pixel_end = pixel_start.checked_add(channels).ok_or_else(invalid_size)?;
            let pixel = row.get(pixel_start..pixel_end).ok_or_else(|| -> BoxError {
                "Обрезанные данные пикселей gdk-pixbuf".into()
            })?;
            output.extend_from_slice(&pixel[..3]);
            output.push(if channels == 4 { pixel[3] } else { 255 });
        }
    }

    RgbaImage::from_raw(width as u32, height as u32, output).ok_or_else(|| -> BoxError {
        "Не удалось собрать RGBA-изображение из данных gdk-pixbuf".into()
    })
}

/// Decode an image file to RGBA.
///
/// The `image` crate is tried first so PNG, BMP and ICO keep their existing
/// behaviour. Formats intentionally left out of the `image` build (JPEG,
/// WebP, GIF and anything else gdk-pixbuf has a loader for) fall back to
/// gdk-pixbuf. If neither decoder can read the file, both reasons are
/// reported together with the path.
pub fn decode_file_to_rgba(src: &Path) -> Result<RgbaImage, BoxError> {
    let image_result = image::ImageReader::open(src)
        .and_then(|reader| reader.with_guessed_format())
        .map_err(|error| error.to_string())
        .and_then(|reader| reader.decode().map_err(|error| error.to_string()))
        .map(|image| image.to_rgba8());
    let image_error = match image_result {
        Ok(frame) => return Ok(frame),
        Err(error) => error,
    };

    let pixbuf_result = gdk_pixbuf::Pixbuf::from_file(src)
        .map_err(|error| error.to_string())
        .and_then(|pixbuf| {
            let pixels = pixbuf.read_pixel_bytes();
            pixbuf_pixels_to_rgba(
                pixbuf.width(),
                pixbuf.height(),
                pixbuf.rowstride(),
                pixbuf.n_channels(),
                pixbuf.has_alpha(),
                pixbuf.bits_per_sample(),
                &pixels,
            )
            .map_err(|error| error.to_string())
        });

    match pixbuf_result {
        Ok(frame) => Ok(frame),
        Err(pixbuf_error) => Err(format!(
            "Не удалось декодировать изображение {}: image: {}; gdk-pixbuf: {}",
            src.display(),
            image_error,
            pixbuf_error
        )
        .into()),
    }
}

pub(crate) fn icon_frame(src: &Path, paths: &Paths) -> Result<RgbaImage, BoxError> {
    let frame = if extension_lower(src) == ".svg" {
        let pixbuf = gdk_pixbuf::Pixbuf::from_file_at_size(src, CANVAS as i32, CANVAS as i32)
            .map_err(|error| -> BoxError {
                format!("Не удалось открыть SVG: {}: {error}", file_name_string(src)).into()
            })?;
        let png = pixbuf
            .save_to_bufferv("png", &[])
            .map_err(|error| -> BoxError {
                format!("Не удалось открыть SVG: {}: {error}", file_name_string(src)).into()
            })?;
        image::load_from_memory(&png)
            .map_err(|error| -> BoxError { error.to_string().into() })?
            .to_rgba8()
    } else {
        decode_file_to_rgba(src)?
    };
    // Legacy Iconize PNGs already include our transparent canvas; crop it
    // back off so re-rendering never compounds the padding.
    if is_render(src, paths) {
        if let Some((x, y, width, height)) = alpha_bbox(&frame) {
            if x > 0 || y > 0 || width < frame.width() || height < frame.height() {
                return Ok(image::imageops::crop_imm(&frame, x, y, width, height).to_image());
            }
        }
    }
    Ok(frame)
}

fn alpha_bbox(frame: &RgbaImage) -> Option<(u32, u32, u32, u32)> {
    let (mut min_x, mut min_y) = (u32::MAX, u32::MAX);
    let (mut max_x, mut max_y) = (0_u32, 0_u32);
    let mut found = false;
    for (x, y, pixel) in frame.enumerate_pixels() {
        if pixel[3] > 0 {
            found = true;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    found.then(|| (min_x, min_y, max_x - min_x + 1, max_y - min_y + 1))
}

fn scaled_canvas(frame: &RgbaImage, scale: f64) -> Result<RgbaImage, BoxError> {
    if frame.width() == 0 || frame.height() == 0 {
        return Err("Пустое изображение иконки".into());
    }
    let scale = normalize_scale(scale)?;
    // Keep the original 100% reference (BASE px on a CANVAS canvas). Zoom
    // past 200% makes the artwork larger than the canvas and crops around
    // the centre, exactly like the Python renderer.
    let target = (BASE as f64 * scale).round();
    let ratio = target / frame.width().max(frame.height()) as f64;
    let width = ((frame.width() as f64 * ratio).round() as u32).max(1);
    let height = ((frame.height() as f64 * ratio).round() as u32).max(1);
    let resized = image::imageops::resize(frame, width, height, FilterType::Lanczos3);
    let mut canvas = RgbaImage::new(CANVAS, CANVAS);
    let offset_x = (CANVAS as i64 - width as i64).div_euclid(2);
    let offset_y = (CANVAS as i64 - height as i64).div_euclid(2);
    for y in 0..height {
        let canvas_y = offset_y + y as i64;
        if canvas_y < 0 || canvas_y >= CANVAS as i64 {
            continue;
        }
        for x in 0..width {
            let canvas_x = offset_x + x as i64;
            if canvas_x < 0 || canvas_x >= CANVAS as i64 {
                continue;
            }
            let src = *resized.get_pixel(x, y);
            if src[3] == 0 {
                continue;
            }
            let dst = canvas.get_pixel_mut(canvas_x as u32, canvas_y as u32);
            *dst = alpha_composite(src, *dst);
        }
    }
    Ok(canvas)
}

fn alpha_composite(src: Rgba<u8>, dst: Rgba<u8>) -> Rgba<u8> {
    let src_alpha = src[3] as f64 / 255.0;
    let dst_alpha = dst[3] as f64 / 255.0;
    let out_alpha = src_alpha + dst_alpha * (1.0 - src_alpha);
    if out_alpha <= 0.0 {
        return Rgba([0, 0, 0, 0]);
    }
    let mut out = [0_u8; 4];
    for channel in 0..3 {
        let value = (src[channel] as f64 * src_alpha
            + dst[channel] as f64 * dst_alpha * (1.0 - src_alpha))
            / out_alpha;
        out[channel] = value.round().clamp(0.0, 255.0) as u8;
    }
    out[3] = (out_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
    Rgba(out)
}

fn render_icon(src: &Path, dest: &Path, scale: f64, paths: &Paths) -> Result<String, BoxError> {
    let canvas = scaled_canvas(&icon_frame(src, paths)?, scale)?;
    let mut png = Vec::new();
    canvas
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .map_err(|error| -> BoxError { error.to_string().into() })?;
    publish(dest, &png, 0o644)?;
    Ok(dest.to_string_lossy().into_owned())
}

// ---------------------------------------------------------------------------
// Theme icons (deterministic, unlike Python's filesystem-order rglob)
// ---------------------------------------------------------------------------

fn collect_theme_files(
    dir: &Path,
    depth: usize,
    svg_name: &str,
    png_name: &str,
    svgs: &mut Vec<PathBuf>,
    pngs: &mut Vec<PathBuf>,
) {
    if depth > 10 {
        return;
    }
    let mut entries: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(entries) => entries.flatten().map(|entry| entry.path()).collect(),
        Err(_) => return,
    };
    entries.sort();
    for path in entries {
        let is_symlink = fs::symlink_metadata(&path)
            .map(|meta| meta.file_type().is_symlink())
            .unwrap_or(false);
        if path.is_dir() && !is_symlink {
            collect_theme_files(&path, depth + 1, svg_name, png_name, svgs, pngs);
        } else if path.is_file() {
            let name = file_name_string(&path);
            if name == svg_name {
                svgs.push(path);
            } else if name == png_name {
                pngs.push(path);
            }
        }
    }
}

fn theme_size_hint(path: &Path) -> u32 {
    // Theme paths look like `48x48/apps/name.png` or `scalable/apps/name.svg`.
    let mut best = 0_u32;
    for component in path.components() {
        let text = component.as_os_str().to_string_lossy();
        if let Some((width, _)) = text.split_once('x') {
            if let Ok(size) = width.parse::<u32>() {
                best = best.max(size);
            }
        } else if let Ok(size) = text.parse::<u32>() {
            best = best.max(size);
        }
    }
    best
}

pub(crate) fn locate_theme_icon(name: &str, paths: &Paths) -> Option<PathBuf> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return None;
    }
    let svg_name = format!("{name}.svg");
    let png_name = format!("{name}.png");
    let mut png_candidates: Vec<PathBuf> = Vec::new();
    for root in &paths.theme_roots {
        if !root.is_dir() {
            continue;
        }
        let mut svgs = Vec::new();
        let mut pngs = Vec::new();
        collect_theme_files(root, 0, &svg_name, &png_name, &mut svgs, &mut pngs);
        if !svgs.is_empty() {
            // First root with an SVG wins, as in Python, but the choice
            // inside the root is deterministic: scalable first, then the
            // largest size directory, then the shortest, then lexical.
            svgs.sort_by(|a, b| {
                let scalable = |path: &PathBuf| {
                    path.components()
                        .any(|part| part.as_os_str().to_string_lossy().contains("scalable"))
                };
                scalable(b)
                    .cmp(&scalable(a))
                    .then_with(|| theme_size_hint(b).cmp(&theme_size_hint(a)))
                    .then_with(|| a.as_os_str().len().cmp(&b.as_os_str().len()))
                    .then_with(|| a.cmp(b))
            });
            return svgs.into_iter().next();
        }
        png_candidates.extend(pngs);
    }
    // Largest artwork wins; ties break lexically so the result never
    // depends on directory iteration order.
    png_candidates.sort_by(|a, b| {
        let size = |path: &PathBuf| fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        theme_size_hint(b)
            .cmp(&theme_size_hint(a))
            .then_with(|| size(b).cmp(&size(a)))
            .then_with(|| a.cmp(b))
    });
    png_candidates.into_iter().next()
}

// ---------------------------------------------------------------------------
// Preparing icons: renders, snapshots, sources
// ---------------------------------------------------------------------------

fn snapshot_path(app_id: &str, path: &Path, paths: &Paths) -> PathBuf {
    let key_input = format!("{}:{}", app_id, absolute_path(path).display());
    let key = sha256_hex(key_input.as_bytes());
    paths
        .data
        .join("sources")
        .join(format!("{}{}", &key[..24], extension_lower(path)))
}

fn prepare_path(app_id: &str, path: &Path, scale: f64, paths: &Paths) -> Result<String, BoxError> {
    let content = fs::read(path)?;
    // Version the rendering rule as well as the pixels. Old 1x files were
    // raw copies. The boolean is spelled the Python way (True/False) so
    // hash names match renders produced by the Python implementation.
    let mut hasher = Sha256::new();
    hasher.update(&content);
    hasher.update(
        format!(
            ":v2:{}:{:.2}",
            if is_render(path, paths) {
                "True"
            } else {
                "False"
            },
            scale
        )
        .as_bytes(),
    );
    let digest = {
        let bytes = hasher.finalize();
        let mut out = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    };
    let dest = paths
        .icons
        .join(format!("{}-{}.png", sanitize(app_id), &digest[..16]));
    if !dest.is_file() || fs::metadata(&dest).map(|meta| meta.len()).unwrap_or(0) == 0 {
        render_icon(path, &dest, scale, paths)?;
    }
    let sources_dir = paths.data.join("sources");
    let in_sources = path
        .parent()
        .is_some_and(|parent| canonical_or_absolute(parent) == canonical_or_absolute(&sources_dir));
    if !is_render(path, paths) && !in_sources {
        publish(&snapshot_path(app_id, path, paths), &content, 0o600)?;
    }
    Ok(dest.to_string_lossy().into_owned())
}

/// Prefer the original source, then its private snapshot copy, then a
/// fixed legacy render.
fn source_for_map(map: &Map<String, Value>, app_id: &str, paths: &Paths) -> String {
    let icon = nested_string(map, "overrides", app_id).unwrap_or_default();
    let source = nested_string(map, "sources", app_id)
        .filter(|source| !source.is_empty())
        .unwrap_or_else(|| icon.clone());
    if source.is_empty() || !source.contains('/') {
        return source;
    }
    if is_url(&source) {
        let cached = download_path(&source, paths);
        let backup = snapshot_path(app_id, &cached, paths);
        if !cached.exists() && backup.is_file() {
            return backup.to_string_lossy().into_owned();
        }
        return source;
    }
    let path = expand_user_str(&source);
    if path.is_file() {
        return source;
    }
    let backup = snapshot_path(app_id, &path, paths);
    if backup.is_file() {
        return backup.to_string_lossy().into_owned();
    }
    if icon.is_empty() {
        source
    } else {
        icon
    }
}

pub fn prepare_icon(
    app_id: &str,
    icon: &str,
    scale: f64,
    paths: &Paths,
) -> Result<String, BoxError> {
    let value = icon.trim();
    if value.is_empty() || value.chars().any(|c| c.is_control()) {
        return Err("Некорректное имя иконки".into());
    }
    let scale = normalize_scale(scale)?;
    if is_url(value) {
        let downloaded = download_url(value, paths)?;
        return prepare_path(app_id, &downloaded, scale, paths);
    }
    let path = expand_user_str(value);
    if value.contains('/') || path.is_file() {
        if !path.is_file() {
            return Err(format!("icon file not found: {value}").into());
        }
        return prepare_path(app_id, &path, scale, paths);
    }
    if (scale - 1.0).abs() > 0.001 {
        return match locate_theme_icon(value, paths) {
            Some(located) => prepare_path(app_id, &located, scale, paths),
            None => Err(format!("Не найдена иконка темы: {value}").into()),
        };
    }
    Ok(value.to_owned())
}

fn set_image(
    map: &mut Map<String, Value>,
    canonical: &str,
    icon_value: &str,
    scale: f64,
    paths: &Paths,
) -> Result<String, BoxError> {
    if canonical.trim().is_empty() || canonical.chars().any(|c| c.is_control()) {
        return Err("Некорректный идентификатор приложения".into());
    }
    let mut value = icon_value.trim().to_owned();
    let current = nested_string(map, "overrides", canonical).unwrap_or_default();
    let original = nested_string(map, "sources", canonical).unwrap_or_default();
    if value.starts_with("~/") {
        value = expand_user_str(&value).to_string_lossy().into_owned();
    }
    if !value.is_empty() && (value == current || value == original) {
        value = source_for_map(map, canonical, paths);
    }
    if !is_url(&value) && expand_user_str(&value).is_file() {
        value = absolute_path(&expand_user_str(&value))
            .to_string_lossy()
            .into_owned();
    }
    let prepared = prepare_icon(canonical, &value, scale, paths)?;
    let mut source_value = value.clone();
    if original.contains('/') {
        let original_path = if is_url(&original) {
            download_path(&original, paths)
        } else {
            expand_user_str(&original)
        };
        if absolute_path(Path::new(&value))
            == absolute_path(&snapshot_path(canonical, &original_path, paths))
        {
            source_value = original.clone();
        }
    }
    if !current.is_empty()
        && current != prepared
        && is_render(&expand_user_str(&current), paths)
        && expand_user_str(&current).is_file()
    {
        // The previous image may have been created long before today's
        // edit; keep it alive for a running dock that still holds its URL.
        if let Ok(file) = fs::OpenOptions::new()
            .write(true)
            .open(expand_user_str(&current))
        {
            let _ = file.set_modified(SystemTime::now());
        }
    }
    // Drop case-variant keys for the same app so lookups and sync never
    // see two entries that differ only by letter case.
    for section in ["overrides", "sources", "scales"] {
        let variants: Vec<String> = map
            .get(section)
            .and_then(Value::as_object)
            .map(|section_map| {
                section_map
                    .keys()
                    .filter(|key| {
                        key.as_str() != canonical && key.to_lowercase() == canonical.to_lowercase()
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for variant in variants {
            map_remove(map, section, &variant);
        }
    }
    map_set_string(map, "overrides", canonical, &prepared);
    map_set_string(map, "sources", canonical, &source_value);
    let scale = normalize_scale(scale)?;
    if (scale - 1.0).abs() < f64::EPSILON {
        map_remove(map, "scales", canonical);
    } else {
        map_section_mut(map, "scales").insert(canonical.to_owned(), serde_json::json!(scale));
    }
    Ok(prepared)
}

// ---------------------------------------------------------------------------
// Managed .desktop entries
// ---------------------------------------------------------------------------

fn write_override(key: &str, icon: &str, paths: &Paths) -> Result<(PathBuf, bool), BoxError> {
    // The icon may come straight from a hand-edited config; never let it
    // inject extra lines into the generated .desktop entry.
    if icon.trim().is_empty() || icon.chars().any(|c| c.is_control()) {
        return Err("Некорректное имя иконки".into());
    }
    let src = find_source(key, paths)
        .ok_or_else(|| -> BoxError { format!("no .desktop entry found for {key}").into() })?;
    let file_name = file_name_string(&src);
    let dest = paths.user_apps.join(&file_name);
    let backup = paths.data.join("desktop-originals").join(&file_name);
    if dest.is_file() && !is_managed(&dest) {
        publish(&backup, &fs::read(&dest)?, mode_of(&dest))?;
    }
    let effective_src = if backup.is_file() { backup } else { src };
    let text = String::from_utf8_lossy(&fs::read(&effective_src)?).into_owned();
    let mut lines: Vec<String> = text
        .lines()
        .filter(|line| !line.starts_with(MARKER))
        .map(str::to_owned)
        .collect();
    let mut header: Option<usize> = None;
    let mut main_has_icon = false;
    let mut in_main = false;
    for (index, line) in lines.iter_mut().enumerate() {
        let stripped = line.trim().to_owned();
        if stripped.starts_with('[') {
            in_main = stripped == "[Desktop Entry]";
            if in_main {
                header = Some(index);
            }
            continue;
        }
        if let Some((raw_key, _)) = stripped.split_once('=') {
            let entry_key = raw_key.trim();
            let is_icon_key =
                entry_key == "Icon" || (entry_key.starts_with("Icon[") && entry_key.ends_with(']'));
            if is_icon_key {
                if in_main && entry_key == "Icon" {
                    main_has_icon = true;
                }
                *line = format!("{entry_key}={icon}");
            }
        }
    }
    if !main_has_icon {
        let insert_at = header.map(|index| index + 1).unwrap_or(0);
        lines.insert(insert_at, format!("Icon={icon}"));
    }
    lines.insert(0, format!("{} {}", MARKER, desktop_stem(&file_name)));
    let content = format!("{}\n", lines.join("\n"));
    let changed = publish(&dest, content.as_bytes(), mode_of(&effective_src))?;
    Ok((dest, changed))
}

pub fn cleanup(config: &Config, paths: &Paths) -> Vec<String> {
    let mut active: HashSet<String> = section_entries(config, "overrides")
        .into_iter()
        .map(|(key, _)| key.trim().to_lowercase())
        .collect();
    // Config keys may be aliases; the managed file is named after the
    // canonical desktop id, so keep both spellings alive.
    for key in active.clone() {
        if let Some(src) = find_source(&key, paths) {
            active.insert(desktop_stem(&file_name_string(&src)).to_lowercase());
        }
    }
    let mut removed = Vec::new();
    for path in sorted_desktop_files(&paths.user_apps) {
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let Some(first) = text.lines().next() else {
            continue;
        };
        let first = first.trim();
        if !first.starts_with(MARKER) {
            continue;
        }
        let key = first[MARKER.len()..].trim().to_lowercase();
        let stem = desktop_stem(&file_name_string(&path)).to_lowercase();
        if active.contains(&key) || active.contains(&stem) {
            continue;
        }
        let backup = paths
            .data
            .join("desktop-originals")
            .join(file_name_string(&path));
        let done = if backup.is_file() {
            match fs::read(&backup) {
                Ok(original) => publish(&path, &original, mode_of(&backup))
                    .map(|_| {
                        let _ = fs::remove_file(&backup);
                    })
                    .is_ok(),
                Err(_) => false,
            }
        } else {
            fs::remove_file(&path).is_ok() || !path.exists()
        };
        if done {
            removed.push(path.to_string_lossy().into_owned());
        }
    }
    removed
}

fn cleanup_old_renders(config: &Config, paths: &Paths) {
    // A running dock may still hold the previous URL. Never delete
    // sources, unhashed legacy files, or another app's active icon.
    let mut keep: HashSet<PathBuf> = HashSet::new();
    let mut collect = |map: &Map<String, Value>| {
        for section in ["overrides", "sources"] {
            for (_, value) in nested_entries(map, section) {
                if value.contains('/') && !is_url(&value) {
                    keep.insert(canonical_or_absolute(&expand_user_str(&value)));
                }
            }
        }
    };
    collect(config.root());
    if let Some(tray) = config.section("trayIcons") {
        collect(tray);
    }
    let cutoff = SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(OLD_RENDER_AGE_SECS))
        .unwrap_or(UNIX_EPOCH);
    let Ok(entries) = fs::read_dir(&paths.icons) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = file_name_string(&path);
        if !is_hashed_render_name(&name) {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        let old = meta.modified().map(|mtime| mtime < cutoff).unwrap_or(false);
        if old && !keep.contains(&canonical_or_absolute(&path)) {
            let _ = fs::remove_file(&path);
        }
    }
}

fn is_hashed_render_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".png") else {
        return false;
    };
    let Some((prefix, hash)) = stem.rsplit_once('-') else {
        return false;
    };
    !prefix.is_empty()
        && hash.len() == 16
        && hash
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

fn which(program: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(program);
        if candidate.is_file() && mode_of(&candidate) & 0o111 != 0 {
            return Some(candidate);
        }
    }
    None
}

fn run_quiet(program: &Path, args: &[&Path]) {
    let _ = Command::new(program)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

// ---------------------------------------------------------------------------
// Sync and the public override operations
// ---------------------------------------------------------------------------

pub fn sync(config: &mut Config, paths: &Paths) -> Vec<String> {
    // A standalone sync that repairs the config is one logical operation
    // and records one history entry; inside a larger recorded operation
    // this collapses into that operation's entry.
    match with_recorded_history(paths, || sync_inner(config, paths)) {
        Ok(errors) => errors,
        Err(error) => vec![error.to_string()],
    }
}

fn sync_inner(config: &mut Config, paths: &Paths) -> Vec<String> {
    // The config on disk decides whether cleanup is safe. If it was damaged
    // after `config` was loaded, report that instead of trusting a stale
    // in-memory copy and possibly removing live managed entries.
    if let Err(error) = load_config(paths) {
        return vec![error.to_string()];
    }
    let mut errors: Vec<String> = Vec::new();
    let mut changed = false;
    let mut desktop_changed = false;
    for (key, raw_icon) in section_entries(config, "overrides") {
        let mut icon = raw_icon.trim().to_owned();
        if icon.is_empty() {
            continue;
        }
        let source = source_for_map(config.root(), &key, paths);
        let scale = config_scale(config, "scales", &key);
        if icon.contains('/') && !expand_user_str(&icon).is_file() {
            // The render (or the file it pointed at) is gone; rebuild it
            // from the pinned source or its snapshot.
            match prepare_icon(&key, &source, scale, paths) {
                Ok(prepared) => {
                    config.set_string("overrides", &key, &prepared);
                    icon = prepared;
                    changed = true;
                }
                Err(error) => {
                    errors.push(error.to_string());
                    continue;
                }
            }
        } else if section_string(config, "sources", &key).is_none_or(|source| source.is_empty()) {
            // Pin a legacy output as the source without scaling it again
            // on startup when it already is one of our renders.
            config.set_string("sources", &key, &icon);
            changed = true;
            if !is_render(&expand_user_str(&icon), paths) {
                match prepare_icon(&key, &icon, scale, paths) {
                    Ok(prepared) => {
                        config.set_string("overrides", &key, &prepared);
                        icon = prepared;
                    }
                    Err(error) => {
                        errors.push(error.to_string());
                        continue;
                    }
                }
            }
        }
        match write_override(&key, &icon, paths) {
            Ok((_, updated)) => desktop_changed |= updated,
            Err(error) => errors.push(error.to_string()),
        }
    }
    // A missing tray render is rebuilt from its pinned source or
    // snapshot, exactly like a missing override render above.
    let tray_rebuilds: Vec<(String, String, f64)> = config
        .section("trayIcons")
        .map(|tray| {
            nested_entries(tray, "overrides")
                .into_iter()
                .filter(|(_, tray_icon)| {
                    tray_icon.contains('/') && !expand_user_str(tray_icon).is_file()
                })
                .map(|(key, _)| {
                    let source = source_for_map(tray, &key, paths);
                    let scale = map_scale(tray, "scales", &key);
                    (key, source, scale)
                })
                .collect()
        })
        .unwrap_or_default();
    for (key, source, scale) in tray_rebuilds {
        match set_image(config.tray_settings_mut(), &key, &source, scale, paths) {
            Ok(_) => changed = true,
            Err(error) => errors.push(error.to_string()),
        }
    }
    if changed {
        if let Err(error) = save_config(config, paths) {
            errors.push(error.to_string());
        }
    }
    let removed = cleanup(config, paths);
    if errors.is_empty() {
        cleanup_old_renders(config, paths);
    }
    if desktop_changed || !removed.is_empty() {
        if let Some(updater) = which("update-desktop-database") {
            run_quiet(&updater, &[paths.user_apps.as_path()]);
        }
        let desktop = env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .to_lowercase();
        if desktop.contains("kde") {
            if let Some(rebuild) = which("kbuildsycoca6").or_else(|| which("kbuildsycoca5")) {
                run_quiet(&rebuild, &[]);
            }
        }
    }
    errors
}

pub fn set_override(
    app_id: &str,
    icon: &str,
    scale: f64,
    paths: &Paths,
) -> Result<String, BoxError> {
    with_recorded_history(paths, || set_override_inner(app_id, icon, scale, paths))?
}

fn set_override_inner(
    app_id: &str,
    icon: &str,
    scale: f64,
    paths: &Paths,
) -> Result<String, BoxError> {
    let mut config = load_config(paths)?;
    let src = find_source(app_id, paths)
        .ok_or_else(|| -> BoxError { format!("no .desktop entry found for {app_id}").into() })?;
    let canonical = desktop_stem(&file_name_string(&src)).to_owned();
    let prepared = set_image(config.root_mut(), &canonical, icon, scale, paths)?;
    // Drop alias keys that resolve to the same desktop entry.
    for existing in config.keys("overrides") {
        if existing == canonical {
            continue;
        }
        let resolves_here = find_source(&existing, paths)
            .is_some_and(|found| desktop_stem(&file_name_string(&found)) == canonical);
        if resolves_here {
            config.remove("overrides", &existing);
            config.remove("scales", &existing);
            config.remove("sources", &existing);
        }
    }
    save_config(&config, paths)?;
    let errors = sync(&mut config, paths);
    if !errors.is_empty() {
        return Err(errors.join("; ").into());
    }
    Ok(prepared)
}

pub fn reset_override(app_id: &str, paths: &Paths) -> Result<(), BoxError> {
    with_recorded_history(paths, || reset_override_inner(app_id, paths))?
}

fn reset_override_inner(app_id: &str, paths: &Paths) -> Result<(), BoxError> {
    let mut config = load_config(paths)?;
    let src = find_source(app_id, paths);
    let canonical = src
        .as_ref()
        .map(|found| desktop_stem(&file_name_string(found)).to_owned())
        .unwrap_or_else(|| app_id.to_owned());
    let mut keys: HashSet<String> = HashSet::new();
    for section in ["overrides", "scales", "sources"] {
        keys.extend(config.keys(section));
    }
    for existing in keys {
        let resolves_here = src.is_some()
            && find_source(&existing, paths)
                .is_some_and(|found| desktop_stem(&file_name_string(&found)) == canonical);
        if existing.to_lowercase() == canonical.to_lowercase() || resolves_here {
            config.remove("overrides", &existing);
            config.remove("scales", &existing);
            config.remove("sources", &existing);
        }
    }
    save_config(&config, paths)?;
    let _ = sync(&mut config, paths);
    Ok(())
}

pub fn reset_all(paths: &Paths) -> Result<(), BoxError> {
    with_recorded_history(paths, || reset_all_inner(paths))?
}

fn reset_all_inner(paths: &Paths) -> Result<(), BoxError> {
    let mut config = load_config(paths)?;
    for key in ["overrides", "scales", "sources", "trayIcons", "tray"] {
        config
            .root_mut()
            .insert(key.to_owned(), Value::Object(Map::new()));
    }
    save_config(&config, paths)?;
    let _ = sync(&mut config, paths);
    Ok(())
}

pub fn set_tray(
    app_id: &str,
    icon: &str,
    scale: f64,
    aliases: Vec<String>,
    paths: &Paths,
) -> Result<String, BoxError> {
    let mut config = load_config(paths)?;
    let prepared = set_image(config.tray_settings_mut(), app_id, icon, scale, paths)?;
    config.section_mut("tray").insert(
        app_id.to_owned(),
        Value::Array(aliases.into_iter().map(Value::String).collect()),
    );
    save_config(&config, paths)?;
    Ok(prepared)
}

pub fn reset_tray(app_id: &str, paths: &Paths) -> Result<(), BoxError> {
    let mut config = load_config(paths)?;
    // Keys are matched case-insensitively everywhere else, so remove every
    // case variant, not just the exact spelling.
    let tray_keys: Vec<String> = config
        .section("tray")
        .map(|tray| {
            tray.keys()
                .filter(|key| key.to_lowercase() == app_id.to_lowercase())
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    for key in tray_keys {
        config.remove("tray", &key);
    }
    let settings = config.tray_settings_mut();
    for section in ["overrides", "sources", "scales"] {
        let keys: Vec<String> = settings
            .get(section)
            .and_then(Value::as_object)
            .map(|section_map| {
                section_map
                    .keys()
                    .filter(|key| key.to_lowercase() == app_id.to_lowercase())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for key in keys {
            map_remove(settings, section, &key);
        }
    }
    save_config(&config, paths)
}

pub fn import_shima(path: Option<&Path>, paths: &Paths) -> Result<usize, BoxError> {
    with_recorded_history(paths, || import_shima_inner(path, paths))?
}

fn import_shima_inner(path: Option<&Path>, paths: &Paths) -> Result<usize, BoxError> {
    let shell_path = match path {
        Some(path) => expand_user_str(&path.to_string_lossy()),
        None => home_dir().join(".config/ryoku/shell.json"),
    };
    let data: Value = serde_json::from_slice(&fs::read(&shell_path)?)
        .map_err(|error| -> BoxError { error.to_string().into() })?;
    let appearance = data
        .get("inir")
        .and_then(|inir| inir.get("appearance"))
        .and_then(Value::as_object);
    let overrides = appearance
        .and_then(|appearance| appearance.get("appIconOverrides"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let scales = appearance
        .and_then(|appearance| appearance.get("appIconSizes"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut config = load_config(paths)?;
    let mut imported = 0_usize;
    let mut app_ids: Vec<&String> = overrides.keys().collect();
    app_ids.sort();
    for app_id in app_ids {
        let Some(icon) = overrides.get(app_id).and_then(Value::as_str) else {
            continue;
        };
        if icon.trim().is_empty() {
            continue;
        }
        let Some(src) = find_source(app_id, paths) else {
            continue;
        };
        let canonical = desktop_stem(&file_name_string(&src)).to_owned();
        let scale = parse_scale_value(scales.get(app_id));
        if set_image(config.root_mut(), &canonical, icon, scale, paths).is_ok() {
            imported += 1;
        }
    }
    save_config(&config, paths)?;
    let _ = sync(&mut config, paths);
    Ok(imported)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default();
            let path = env::temp_dir().join(format!(
                "iconize-core-test-{name}-{}-{}-{stamp}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct Fixture {
        _tmp: TempDir,
        root: PathBuf,
        sys_dir: PathBuf,
        icon: PathBuf,
        paths: Paths,
    }

    fn fixture(name: &str) -> Fixture {
        let tmp = TempDir::new(name);
        let root = tmp.0.clone();
        let sys_dir = root.join("apps");
        fs::create_dir_all(&sys_dir).unwrap();
        fs::write(
            sys_dir.join("zen.desktop"),
            "[Desktop Entry]\nName=Zen Browser\nExec=zen\nIcon=zen\nType=Application\n",
        )
        .unwrap();
        let icon = root.join("icon.png");
        RgbaImage::from_pixel(64, 64, Rgba([255, 0, 0, 255]))
            .save(&icon)
            .unwrap();
        let data = root.join("data/iconize");
        let paths = Paths {
            config: root.join("config/iconize/config.json"),
            icons: data.join("icons"),
            data,
            cache: root.join("cache/iconize/downloads"),
            user_apps: root.join("data/applications"),
            search_dirs: vec![sys_dir.clone()],
            theme_roots: vec![root.join("themes")],
        };
        fs::create_dir_all(paths.config.parent().unwrap()).unwrap();
        fs::write(
            &paths.config,
            "{\"overrides\": {}, \"scales\": {}, \"sources\": {}}\n",
        )
        .unwrap();
        Fixture {
            _tmp: tmp,
            root,
            sys_dir,
            icon,
            paths,
        }
    }

    #[test]
    fn parse_list_and_find() {
        let fx = fixture("parse");
        fs::write(
            fx.sys_dir.join("hidden.desktop"),
            "[Desktop Entry]\nName=Hidden\nExec=x\nIcon=x\nType=Application\nHidden=true\n",
        )
        .unwrap();
        fs::write(
            fx.sys_dir.join("nodisplay.desktop"),
            "[Desktop Entry]\nName=NoDisplay\nExec=x\nIcon=x\nType=Application\nNoDisplay=true\n",
        )
        .unwrap();
        fs::write(
            fx.sys_dir.join("dockonly.desktop"),
            "[Desktop Entry]\nName=Dock Only\nExec=x\nIcon=x\nType=Application\nNoDisplay=true\nStartupWMClass=dockonly\n",
        )
        .unwrap();
        fs::write(
            fx.sys_dir.join("link.desktop"),
            "[Desktop Entry]\nName=Link\nType=Link\nURL=https://example.com\n",
        )
        .unwrap();
        fs::write(
            fx.sys_dir.join("com.example.zen.desktop"),
            "[Desktop Entry]\nName=Other Zen\nExec=other\nIcon=other\nType=Application\n",
        )
        .unwrap();
        let apps = list_apps(&fx.paths);
        let ids: Vec<&str> = apps.iter().map(|app| app.app_id.as_str()).collect();
        assert!(ids.contains(&"zen"));
        assert!(ids.contains(&"dockonly"));
        assert!(ids.contains(&"com.example.zen"));
        assert!(!ids.contains(&"hidden"));
        assert!(!ids.contains(&"nodisplay"));
        assert!(!ids.contains(&"link"));
        let zen = apps.iter().find(|app| app.app_id == "zen").unwrap();
        assert_eq!(zen.name, "Zen Browser");
        assert_eq!(zen.original_icon, "zen");
        assert!(!zen.managed);
        // Exact desktop id wins over the suffix candidate of the other app.
        assert_eq!(
            find_source("zen", &fx.paths).unwrap(),
            fx.sys_dir.join("zen.desktop")
        );
        assert_eq!(
            find_source("com.example.zen", &fx.paths).unwrap(),
            fx.sys_dir.join("com.example.zen.desktop")
        );
        assert!(find_source("absent", &fx.paths).is_none());
    }

    #[test]
    fn normalize_scale_rules() {
        assert_eq!(normalize_scale(1.0).unwrap(), 1.0);
        assert_eq!(normalize_scale(0.1).unwrap(), MIN_SCALE);
        assert_eq!(normalize_scale(99.0).unwrap(), MAX_SCALE);
        assert_eq!(normalize_scale(1.234).unwrap(), 1.23);
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -1.0] {
            assert!(normalize_scale(bad).is_err());
        }
    }

    #[test]
    fn render_png_with_scale_and_alpha() {
        let fx = fixture("render");
        let prepared = prepare_icon("zen", &fx.icon.to_string_lossy(), 0.5, &fx.paths).unwrap();
        assert!(prepared.ends_with(".png"));
        assert_eq!(Path::new(&prepared).parent().unwrap(), fx.paths.icons);
        let frame = image::open(&prepared).unwrap().to_rgba8();
        assert_eq!(frame.dimensions(), (CANVAS, CANVAS));
        assert_eq!(frame.get_pixel(0, 0)[3], 0);
        assert_eq!(frame.get_pixel(512, 512), &Rgba([255, 0, 0, 255]));
        let (_, _, width, height) = alpha_bbox(&frame).unwrap();
        assert_eq!((width, height), (256, 256));
        // Re-preparing the same source and scale reuses the hash name.
        let again = prepare_icon("zen", &fx.icon.to_string_lossy(), 0.5, &fx.paths).unwrap();
        assert_eq!(prepared, again);
    }

    #[test]
    fn write_and_cleanup_managed_desktop() {
        let fx = fixture("cleanup");
        fs::create_dir_all(&fx.paths.user_apps).unwrap();
        let dest = fx.paths.user_apps.join("zen.desktop");
        let original = "[Desktop Entry]\nName=Local\nExec=custom\nIcon = old\nIcon[ru]=localized\n\n[Desktop Action new]\nName=New Window\nExec=custom --new\nIcon=old\n";
        fs::write(&dest, original).unwrap();
        let icon_value = fx.icon.to_string_lossy().into_owned();
        let (written, changed) = write_override("zen", &icon_value, &fx.paths).unwrap();
        assert_eq!(written, dest);
        assert!(changed);
        let text = fs::read_to_string(&dest).unwrap();
        assert!(text.starts_with(MARKER));
        assert!(text.contains(&format!("Icon={icon_value}")));
        assert!(text.contains(&format!("Icon[ru]={icon_value}")));
        assert!(text.contains("Exec=custom"));
        assert!(!text.contains("old"));
        // No active override in the config: cleanup restores the backup.
        let config = load_config(&fx.paths).unwrap();
        let removed = cleanup(&config, &fx.paths);
        assert_eq!(removed, vec![dest.to_string_lossy().into_owned()]);
        assert_eq!(fs::read_to_string(&dest).unwrap(), original);
    }

    #[test]
    fn set_and_reset_override_on_fake_paths() {
        let fx = fixture("override");
        let prepared = set_override("zen", &fx.icon.to_string_lossy(), 1.5, &fx.paths).unwrap();
        assert_eq!(Path::new(&prepared).parent().unwrap(), fx.paths.icons);
        assert!(Path::new(&prepared).is_file());
        let config = load_config(&fx.paths).unwrap();
        assert_eq!(
            config.get_string("overrides", "zen"),
            Some(prepared.clone())
        );
        assert_eq!(
            config.get_string("sources", "zen"),
            Some(fx.icon.to_string_lossy().into_owned())
        );
        let dest = fx.paths.user_apps.join("zen.desktop");
        assert!(fs::read_to_string(&dest)
            .unwrap()
            .contains(&format!("Icon={prepared}")));
        let app = list_apps(&fx.paths)
            .into_iter()
            .find(|app| app.app_id == "zen")
            .unwrap();
        assert!(app.managed);
        assert_eq!(app.icon, prepared);
        reset_override("zen", &fx.paths).unwrap();
        let config = load_config(&fx.paths).unwrap();
        assert!(config.keys("overrides").is_empty());
        assert!(!dest.exists());
    }

    #[test]
    fn import_shima_overrides() {
        let fx = fixture("shima");
        let shell = fx.root.join("shell.json");
        let payload = serde_json::json!({
            "inir": {"appearance": {
                "appIconOverrides": {"zen": fx.icon.to_string_lossy(), "absent": fx.icon.to_string_lossy()},
                "appIconSizes": {"zen": 1.2}
            }}
        });
        fs::write(&shell, payload.to_string()).unwrap();
        let count = import_shima(Some(&shell), &fx.paths).unwrap();
        assert_eq!(count, 1);
        let config = load_config(&fx.paths).unwrap();
        assert!(config.get_string("overrides", "zen").is_some());
        assert_eq!(config_scale(&config, "scales", "zen"), 1.2);
    }

    #[test]
    fn theme_lookup_is_deterministic() {
        let fx = fixture("theme");
        let scalable = fx.paths.theme_roots[0].join("hicolor/scalable/apps");
        let sized = fx.paths.theme_roots[0].join("hicolor/48x48/apps");
        fs::create_dir_all(&scalable).unwrap();
        fs::create_dir_all(&sized).unwrap();
        fs::write(scalable.join("zen.svg"), "<svg/>").unwrap();
        fs::write(sized.join("zen.svg"), "<svg/>").unwrap();
        fs::write(sized.join("zen.png"), b"png").unwrap();
        assert_eq!(
            locate_theme_icon("zen", &fx.paths).unwrap(),
            scalable.join("zen.svg")
        );
        assert!(locate_theme_icon("../zen", &fx.paths).is_none());
    }

    #[test]
    fn download_url_validation_is_as_strict_as_providers() {
        for url in [
            "https://example.com:0/icon.png",
            "https://example.com:99999/icon.png",
            "https://example.com:+80/icon.png",
            "https://example.com:/icon.png",
            "https://[::1::2]/icon.png",
            "https://[12345::]/icon.png",
            "https://[127.0.0.1]/icon.png",
            "https://[gggg::1]/icon.png",
            "https://[::ffff:999.0.0.1]/icon.png",
            "https://[::1]extra/icon.png",
            "https://[::1/icon.png",
            "https://[::1]:0/icon.png",
            "https://::1/icon.png",
            "https://user:pass@example.com/icon.png",
            "https://example.com/icon{1,2}.png",
            "https://example.com/icon}.png",
            "https://example.com/icon<.png",
            "https://example.com/icon>.png",
            "https://example.com/icon`.png",
            "https://example.com/icon|.png",
            "https://example.com/icon^.png",
            "https://example.com\\icon.png",
            "https://exa mple.com/icon.png",
            "ftp://example.com/icon.png",
            "https:///icon.png",
            "",
        ] {
            assert!(validate_download_url(url).is_err(), "{url}");
        }
        for url in [
            "https://example.com/icon.png",
            "https://example.com:8443/icon.png",
            "http://localhost:8080/icon.svg",
            "https://[2001:db8::1]/icon.png",
            "https://[2001:db8::1]:8443/icon.png",
            "https://[::ffff:127.0.0.1]/icon.png",
            // Glob characters that stay legal in a path; --globoff is
            // what stops curl from expanding them.
            "https://example.com/icon[1].png",
            "https://example.com/*.png",
        ] {
            assert!(validate_download_url(url).is_ok(), "{url}");
        }
    }

    #[test]
    fn curl_download_args_are_glob_safe_and_bounded() {
        let args = curl_download_args("https://example.com/icon[1].png");
        assert_eq!(args.first().map(String::as_str), Some("-q"));
        assert!(args.iter().any(|arg| arg == "--globoff"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "--max-redirs" && pair[1] == "5"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "--max-filesize" && pair[1] == MAX_DOWNLOAD_BYTES.to_string()));
        assert_eq!(args.iter().rev().nth(1).map(String::as_str), Some("--"));
        assert_eq!(
            args.last().map(String::as_str),
            Some("https://example.com/icon[1].png")
        );
    }

    #[test]
    fn download_cache_name_matches_python_edge_cases() {
        let paths = Paths {
            cache: PathBuf::from("/tmp/iconize-cache"),
            ..Paths::default()
        };
        let name = |url: &str| {
            download_path(url, &paths)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        };
        // Python: Path('/.svg').suffix is '' and Path('/icon.svg/').suffix
        // is '.svg'; the authority alone never supplies a suffix.
        assert!(name("https://example.com/.svg").ends_with(".png"));
        assert!(name("https://example.com/.svg?v=2").ends_with(".png"));
        assert!(name("https://example.com/icon.svg/").ends_with(".svg"));
        assert!(name("https://example.com/icon.svg/?v=2").ends_with(".svg"));
        assert!(name("https://example.svg").ends_with(".png"));
        assert!(name("https://example.com/.hidden.svg").ends_with(".svg"));
        assert!(name("https://example.com/icon.PNG?v=2").ends_with(".png"));
        assert!(name("https://example.com/icon.unknown").ends_with(".png"));
        assert_eq!(name("https://example.com/icon.svg").len(), 36);
        // The hash is over the trimmed URL, as in Python download_url.
        assert_eq!(
            download_path(" https://example.com/icon.svg ", &paths),
            download_path("https://example.com/icon.svg", &paths)
        );
    }

    #[test]
    fn corrupt_config_sync_reports_error_and_keeps_active_desktop() {
        let fx = fixture("corrupt-sync");
        set_override("zen", &fx.icon.to_string_lossy(), 1.2, &fx.paths).unwrap();
        let dest = fx.paths.user_apps.join("zen.desktop");
        let desktop_before = fs::read(&dest).unwrap();
        let mut config = load_config(&fx.paths).unwrap();
        let corrupt = b"{\"overrides\":".to_vec();
        fs::write(&fx.paths.config, &corrupt).unwrap();

        let errors = sync(&mut config, &fx.paths);

        assert!(!errors.is_empty());
        assert_eq!(fs::read(&dest).unwrap(), desktop_before);
        assert_eq!(fs::read(&fx.paths.config).unwrap(), corrupt);
    }

    #[test]
    fn save_config_refuses_to_overwrite_corrupt_config() {
        let fx = fixture("corrupt-save");
        let corrupt = b"not json\n".to_vec();
        fs::write(&fx.paths.config, &corrupt).unwrap();
        let mut config = Config::default();
        config.set_string("overrides", "zen", "/tmp/replacement.png");

        assert!(save_config(&config, &fx.paths).is_err());
        assert_eq!(fs::read(&fx.paths.config).unwrap(), corrupt);
    }

    #[test]
    fn save_config_preserves_unknown_fields_mode_and_newline() {
        use std::os::unix::fs::PermissionsExt;

        let fx = fixture("save-preserves");
        let palette = serde_json::json!({
            "enabled": true,
            "colors": ["#ffffff", "#000000"],
            "nested": {"keep": 1}
        });
        let future = serde_json::json!({
            "version": 99,
            "flags": [true, null, "future"]
        });
        let initial = serde_json::json!({
            "overrides": {},
            "scales": {},
            "sources": {},
            "palette": palette.clone(),
            "futureField": future.clone()
        });
        fs::write(&fx.paths.config, initial.to_string()).unwrap();
        fs::set_permissions(&fx.paths.config, fs::Permissions::from_mode(0o644)).unwrap();

        let mut config = load_config(&fx.paths).unwrap();
        config.set_string("overrides", "zen", "/tmp/icon.png");
        save_config(&config, &fx.paths).unwrap();

        let bytes = fs::read(&fx.paths.config).unwrap();
        assert!(bytes.ends_with(b"\n"));
        assert!(!bytes.ends_with(b"\n\n"));
        assert_eq!(
            fs::metadata(&fx.paths.config).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let saved: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(saved.get("palette"), Some(&palette));
        assert_eq!(saved.get("futureField"), Some(&future));
        assert_eq!(
            saved.pointer("/overrides/zen").and_then(Value::as_str),
            Some("/tmp/icon.png")
        );
    }

    #[test]
    fn invalid_new_icon_does_not_change_existing_override() {
        let fx = fixture("invalid-icon");
        let prepared = set_override("zen", &fx.icon.to_string_lossy(), 1.3, &fx.paths).unwrap();
        let dest = fx.paths.user_apps.join("zen.desktop");
        let desktop_before = fs::read(&dest).unwrap();
        let invalid = fx.root.join("invalid.png");
        fs::write(&invalid, b"not an image").unwrap();

        assert!(set_override("zen", &invalid.to_string_lossy(), 0.7, &fx.paths).is_err());

        let config = load_config(&fx.paths).unwrap();
        assert_eq!(config.get_string("overrides", "zen"), Some(prepared));
        assert_eq!(
            config.get_string("sources", "zen"),
            Some(fx.icon.to_string_lossy().into_owned())
        );
        assert_eq!(config_scale(&config, "scales", "zen"), 1.3);
        assert_eq!(fs::read(&dest).unwrap(), desktop_before);
    }

    #[test]
    fn noop_sync_does_not_replace_live_managed_desktop() {
        let fx = fixture("noop-sync");
        set_override("zen", &fx.icon.to_string_lossy(), 1.2, &fx.paths).unwrap();
        let dest = fx.paths.user_apps.join("zen.desktop");
        let before = (
            fs::read(&dest).unwrap(),
            fs::metadata(&dest).unwrap().modified().unwrap(),
        );
        let mut config = load_config(&fx.paths).unwrap();

        assert_eq!(sync(&mut config, &fx.paths), Vec::<String>::new());

        let after = (
            fs::read(&dest).unwrap(),
            fs::metadata(&dest).unwrap().modified().unwrap(),
        );
        assert_eq!(after, before);
    }

    #[test]
    fn reset_restores_user_desktop_localized_and_action_icons() {
        use std::os::unix::fs::PermissionsExt;

        let fx = fixture("reset-localized");
        fs::create_dir_all(&fx.paths.user_apps).unwrap();
        let dest = fx.paths.user_apps.join("zen.desktop");
        let original = "[Desktop Entry]\nName=Local\nExec=custom\nIcon = old-main\nIcon[ru]=old-localized\nType=Application\n\n[Desktop Action new]\nName=New Window\nExec=custom --new-window\nIcon=old-action\nIcon[ru]=old-action-localized\n";
        fs::write(&dest, original).unwrap();
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o755)).unwrap();

        let prepared = set_override("zen", &fx.icon.to_string_lossy(), 1.3, &fx.paths).unwrap();
        let managed = fs::read_to_string(&dest).unwrap();
        assert_eq!(managed.matches(&format!("Icon={prepared}")).count(), 2);
        assert_eq!(managed.matches(&format!("Icon[ru]={prepared}")).count(), 2);
        assert!(!managed.contains("old-"));

        reset_override("zen", &fx.paths).unwrap();

        assert_eq!(fs::read_to_string(&dest).unwrap(), original);
        assert_eq!(
            fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert!(load_config(&fx.paths).unwrap().keys("overrides").is_empty());
    }

    #[test]
    fn pixbuf_pixel_conversion_handles_rgb_rgba_and_rowstride_padding() {
        let rgb = pixbuf_pixels_to_rgba(
            2,
            2,
            8,
            3,
            false,
            8,
            &[255, 0, 0, 0, 255, 0, 99, 99, 0, 0, 255, 255, 255, 0, 88, 88],
        )
        .unwrap();
        assert_eq!(rgb.dimensions(), (2, 2));
        assert_eq!(rgb.get_pixel(0, 0), &Rgba([255, 0, 0, 255]));
        assert_eq!(rgb.get_pixel(1, 0), &Rgba([0, 255, 0, 255]));
        assert_eq!(rgb.get_pixel(0, 1), &Rgba([0, 0, 255, 255]));
        assert_eq!(rgb.get_pixel(1, 1), &Rgba([255, 255, 0, 255]));

        let rgba = pixbuf_pixels_to_rgba(
            2,
            2,
            10,
            4,
            true,
            8,
            &[
                10, 20, 30, 40, 50, 60, 70, 80, 99, 99, 90, 100, 110, 120, 130, 140, 150, 160, 88,
                88,
            ],
        )
        .unwrap();
        assert_eq!(rgba.dimensions(), (2, 2));
        assert_eq!(rgba.get_pixel(0, 0), &Rgba([10, 20, 30, 40]));
        assert_eq!(rgba.get_pixel(1, 0), &Rgba([50, 60, 70, 80]));
        assert_eq!(rgba.get_pixel(0, 1), &Rgba([90, 100, 110, 120]));
        assert_eq!(rgba.get_pixel(1, 1), &Rgba([130, 140, 150, 160]));
    }

    #[test]
    fn pixbuf_pixel_conversion_rejects_broken_parameters() {
        for result in [
            pixbuf_pixels_to_rgba(0, 1, 4, 4, true, 8, &[0; 4]),
            pixbuf_pixels_to_rgba(1, 1, 3, 3, false, 16, &[0; 3]),
            pixbuf_pixels_to_rgba(1, 1, 2, 2, false, 8, &[0; 2]),
            pixbuf_pixels_to_rgba(1, 1, 4, 3, true, 8, &[0; 4]),
            pixbuf_pixels_to_rgba(2, 1, 5, 3, false, 8, &[0; 6]),
            pixbuf_pixels_to_rgba(2, 2, 6, 3, false, 8, &[0; 11]),
            pixbuf_pixels_to_rgba(1, 1, -4, 4, true, 8, &[0; 4]),
        ] {
            assert!(result.is_err());
        }
    }

    #[test]
    fn decode_file_to_rgba_falls_back_to_gdk_pixbuf_for_jpeg() {
        let fx = fixture("decode-jpeg");
        // JPEG has no alpha channel; encoding an RGBA pixbuf through
        // gdk-pixbuf does not preserve the red fill in this fixture.
        let pixbuf =
            gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, false, 8, 64, 64).unwrap();
        pixbuf.fill(0xff00_00ff);
        let jpeg = pixbuf
            .save_to_bufferv("jpeg", &[("quality", "100")])
            .unwrap();
        let path = fx.root.join("icon.jpg");
        fs::write(&path, jpeg).unwrap();

        let frame = decode_file_to_rgba(&path).unwrap();

        assert_eq!(frame.dimensions(), (64, 64));
        let center = frame.get_pixel(32, 32);
        assert!(center[0] > 200 && center[1] < 80 && center[2] < 80);
        assert_eq!(center[3], 255);
    }

    #[test]
    fn decode_file_to_rgba_reports_both_decoders_and_path() {
        let fx = fixture("decode-error");
        let error_text = |path: &Path| match decode_file_to_rgba(path) {
            Ok(_) => panic!("decoding {} unexpectedly succeeded", path.display()),
            Err(error) => error.to_string(),
        };

        let missing = fx.root.join("absent.jpg");
        let error = error_text(&missing);
        assert!(error.contains(&missing.display().to_string()));
        assert!(error.contains("image:"));
        assert!(error.contains("gdk-pixbuf:"));

        let icns = fx.root.join("icon.icns");
        fs::write(&icns, b"not an icns").unwrap();
        let error = error_text(&icns);
        assert!(error.contains(&icns.display().to_string()));
        assert!(error.contains("image:"));
        assert!(error.contains("gdk-pixbuf:"));
    }
}
