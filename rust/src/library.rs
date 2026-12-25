//! Local collections, portable packs and bounded, immutable icon history.
//!
//! Data layout, compatible with the Python implementation.
//! `packs.json` maps a pack name to an `iconize-pack` document.
//! `history.json` holds at most 40 `{time, state}` entries, oldest first.
//! `history-current.json` holds `{key, state}` for the saved state.
//! `favorites.json` holds `{path, title, source, author}` objects.
//! `library-assets/<sha256>.<ext>` holds pinned copies of icon files.
//!
//! A saved state contains `overrides`, `sources`, `scales`, `trayIcons`
//! and `tray`, but never `palette` or other configuration fields.

use crate::config::{
    map_get_string, map_remove, map_section_mut, map_set_string, publish, BoxError, Config,
};
use crate::core::{
    download_url, list_apps, load_config, normalize_scale, prepare_icon, save_config, sync,
    with_history_suppressed, with_recorded_history, Paths,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

const PACK_LIMIT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PACK_ENTRIES: usize = 1000;
const MAX_PNG_BYTES: usize = 10 * 1024 * 1024;
const MAX_PNG_DIMENSION: u32 = 2048;
const HISTORY_LIMIT: usize = 40;
const STATE_KEYS: [&str; 5] = ["overrides", "sources", "scales", "trayIcons", "tray"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub id: String,
    pub title: String,
    pub created_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pack {
    pub name: String,
    pub entries: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Favorite {
    pub path: String,
    pub title: String,
    pub source: String,
}

/// One entry of a pack, detailed enough for a review screen and for
/// searching packs by application. `kind` is `"dock"` or `"tray"`, as in
/// the `.iconize` format. `image_path` is the entry artwork pinned into
/// `library-assets` (the same content-addressed PNG `apply_pack` uses),
/// ready to use as a thumbnail; it is `None` only if pinning failed, in
/// which case the entry is still listed.
#[derive(Clone, Debug, PartialEq)]
pub struct PackEntryDetail {
    pub kind: String,
    pub app_id: String,
    pub name: String,
    pub scale: f64,
    pub image_path: Option<PathBuf>,
}

/// A whole pack with per-entry details. For a stored pack, `name` is the
/// key in `packs.json` (the name `apply_pack`/`delete_pack` expect), even
/// if a hand-edited document carries a different inner name.
#[derive(Clone, Debug, PartialEq)]
pub struct PackDetail {
    pub name: String,
    pub entries: Vec<PackEntryDetail>,
}

impl PackDetail {
    /// Token search over the pack name and every entry name/app id,
    /// case-insensitively: every whitespace-separated word must match.
    pub fn matches_search(&self, query: &str) -> bool {
        let mut text = self.name.clone();
        for entry in &self.entries {
            text.push(' ');
            text.push_str(&entry.name);
            text.push(' ');
            text.push_str(&entry.app_id);
        }
        let text = text.to_lowercase();
        query
            .to_lowercase()
            .split_whitespace()
            .all(|word| text.contains(word))
    }
}

/// One application inside a history snapshot. `icon` is the saved
/// override value (a pinned `library-assets` path in recorded states), `source` the saved source value; either is `None` when the
/// snapshot had no override for this app, i.e. the original icon.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryAppDetail {
    pub kind: String,
    pub app_id: String,
    pub icon: Option<String>,
    pub source: Option<String>,
    pub scale: f64,
}

/// A history snapshot with per-app details, in the same newest-first
/// order and with the same `id` as [`history`].
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryDetail {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub entries: Vec<HistoryAppDetail>,
}

impl HistoryDetail {
    /// The snapshot entry for one app in one scope (`"dock"`/`"tray"`),
    /// matched case-insensitively.
    pub fn entry_for(&self, kind: &str, app_id: &str) -> Option<&HistoryAppDetail> {
        self.entries.iter().find(|entry| {
            entry.kind == kind && entry.app_id.to_lowercase() == app_id.to_lowercase()
        })
    }

    /// Subtitle for a history row focused on one app: its scale as a
    /// percentage, or the original-icon label when the snapshot had no
    /// override for it.
    pub fn subtitle_for(&self, kind: &str, app_id: &str) -> String {
        match self.entry_for(kind, app_id) {
            Some(entry) if entry.icon.is_some() => format!("{:.0} %", entry.scale * 100.0),
            _ => "Исходная иконка".to_owned(),
        }
    }
}

/// A favorite including the `author` attribution stored in
/// `favorites.json`. This is a separate structure so the existing
/// [`Favorite`] shape (and any code constructing it) stays unchanged;
/// `author` is empty for legacy entries that predate the field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FavoriteDetail {
    pub path: String,
    pub title: String,
    pub source: String,
    pub author: String,
}

/// One application selected for [`save_pack_selected`]. `kind` is
/// `"dock"` or `"tray"`, matching the pack entry format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackSelection {
    pub kind: String,
    pub app_id: String,
}

impl PackSelection {
    pub fn new(kind: impl Into<String>, app_id: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            app_id: app_id.into(),
        }
    }

    pub fn dock(app_id: impl Into<String>) -> Self {
        Self::new("dock", app_id)
    }

    pub fn tray(app_id: impl Into<String>) -> Self {
        Self::new("tray", app_id)
    }
}

/// One pack entry assigned to a target application for
/// [`apply_pack_mapped`]. `entry_index` is the entry position in the
/// pack document (the same order [`PackDetail`] exposes), `app_id` is
/// the application the artwork should be applied to, and `name` is its
/// display name, used for tray aliases. Entries without an assignment
/// are skipped, so a pack made for one machine can be remapped onto
/// the applications installed on another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackAssignment {
    pub entry_index: usize,
    pub app_id: String,
    pub name: String,
}

impl PackAssignment {
    pub fn new(entry_index: usize, app_id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            entry_index,
            app_id: app_id.into(),
            name: name.into(),
        }
    }
}

fn error<T>(message: impl Into<String>) -> Result<T, BoxError> {
    Err(message.into().into())
}

fn data_file(paths: &Paths, name: &str) -> PathBuf {
    paths.data.join(format!("{name}.json"))
}

/// Read a JSON data file. A missing file yields `default`; a corrupt file
/// or a root of the wrong shape is an error, so damaged packs, history or
/// favorites are reported instead of being silently replaced on the next
/// write. Other I/O errors are still reported.
fn read_json(path: &Path, default: Value) -> Result<Value, BoxError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(default),
        Err(err) => return Err(Box::new(err)),
    };
    let value: Value = serde_json::from_slice(&bytes).map_err(|error| -> BoxError {
        format!("Повреждён файл данных Iconize {}: {error}", path.display()).into()
    })?;
    let shape_matches = matches!(
        (&value, &default),
        (Value::Object(_), Value::Object(_)) | (Value::Array(_), Value::Array(_))
    );
    if !shape_matches {
        return error(format!(
            "Повреждён файл данных Iconize {}: неверная структура",
            path.display()
        ));
    }
    Ok(value)
}

fn sort_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut sorted = Map::new();
            for key in keys {
                if let Some(item) = map.get(key) {
                    sorted.insert(key.clone(), sort_value(item));
                }
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(sort_value).collect()),
        other => other.clone(),
    }
}

fn write_json(path: &Path, value: &Value) -> Result<(), BoxError> {
    let bytes = serde_json::to_vec(&sort_value(value))?;
    publish(path, &bytes, 0o600)?;
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn pin_bytes(paths: &Paths, bytes: &[u8], extension: &str) -> Result<String, BoxError> {
    let extension: String = extension
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>()
        .to_lowercase();
    let extension = if extension.is_empty() {
        "bin".to_owned()
    } else {
        extension
    };
    let target = paths
        .data
        .join("library-assets")
        .join(format!("{}.{extension}", sha256_hex(bytes)));
    publish(&target, bytes, 0o600)?;
    Ok(target.to_string_lossy().into_owned())
}

fn expand_user(value: &str) -> PathBuf {
    if value == "~" {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
    } else if let Some(rest) = value.strip_prefix("~/") {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join(rest)
    } else {
        PathBuf::from(value)
    }
}

fn is_url(value: &str) -> bool {
    value.starts_with("https://") || value.starts_with("http://")
}

/// Human-readable names keyed by lower-cased app id. Candidates are sorted
/// before insertion, so duplicate ids resolve deterministically regardless
/// of the order the desktop entries or tray items were discovered in.
fn names_by_lower_id<'a>(
    pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> BTreeMap<String, String> {
    let mut candidates: Vec<(String, String, String)> = pairs
        .into_iter()
        .filter_map(|(app_id, name)| {
            let app_id = app_id.trim();
            let name = name.lines().next().unwrap_or_default().trim();
            if app_id.is_empty() || name.is_empty() {
                None
            } else {
                Some((app_id.to_lowercase(), name.to_lowercase(), name.to_owned()))
            }
        })
        .collect();
    candidates.sort();
    let mut names = BTreeMap::new();
    for (app_id, _, name) in candidates {
        names.entry(app_id).or_insert(name);
    }
    names
}

fn desktop_app_names(paths: &Paths) -> BTreeMap<String, String> {
    let apps = list_apps(paths);
    names_by_lower_id(
        apps.iter()
            .map(|app| (app.app_id.as_str(), app.name.as_str())),
    )
}

/// Names of currently running tray apps. An unavailable tray (no socket,
/// no StatusNotifierWatcher, D-Bus error) yields an empty map, so callers
/// fall back to the app id instead of failing.
fn live_tray_names(paths: &Paths, config: &Config) -> BTreeMap<String, String> {
    let Ok(items) = crate::tray::current_items(paths) else {
        return BTreeMap::new();
    };
    let live = crate::tray::live_apps(&items, config);
    let mut names = names_by_lower_id(
        live.iter()
            .map(|app| (app.app_id.as_str(), app.name.as_str())),
    );
    // Raw items cover ids that live_apps rewrote to a saved id or title.
    for (app_id, name) in names_by_lower_id(
        items
            .iter()
            .map(|item| (item.app_id.as_str(), item.name.as_str())),
    ) {
        names.entry(app_id).or_insert(name);
    }
    names
}

fn pack_entry_name(
    tray: bool,
    app_id: &str,
    desktop_names: &BTreeMap<String, String>,
    tray_names: &BTreeMap<String, String>,
) -> String {
    let names = if tray { tray_names } else { desktop_names };
    names
        .get(&app_id.trim().to_lowercase())
        .cloned()
        .unwrap_or_else(|| app_id.to_owned())
}

/// Tray aliases for a pack entry. The canonical app id stays first, exactly
/// as written; the variants from `tray::aliases` follow, de-duplicated
/// without regard to case.
fn tray_alias_values(app_id: &str, entry_name: &str) -> Vec<Value> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut values: Vec<Value> = Vec::new();
    for value in std::iter::once(app_id.to_owned()).chain(crate::tray::aliases(app_id, entry_name))
    {
        let value = value.trim().to_owned();
        if !value.is_empty() && seen.insert(value.to_lowercase()) {
            values.push(Value::String(value));
        }
    }
    values
}

/// Pin a local file into `library-assets`. URLs and bare theme names are
/// kept as they are; `prepare_icon` resolves them again on restore.
fn pin_value(paths: &Paths, value: &str) -> Result<String, BoxError> {
    if is_url(value) {
        return Ok(value.to_owned());
    }
    let path = expand_user(value);
    if !path.is_file() {
        return Ok(value.to_owned());
    }
    let bytes = fs::read(&path)?;
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("bin");
    pin_bytes(paths, &bytes, extension)
}

fn state_of(config: &Config) -> Value {
    let mut state = Map::new();
    for key in STATE_KEYS {
        let value = config
            .value(key)
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));
        let value = if key == "tray" || value.is_object() {
            value
        } else {
            Value::Object(Map::new())
        };
        state.insert(key.to_owned(), value);
    }
    Value::Object(state)
}

fn scope_ref(state: &Value, tray: bool) -> Option<&Map<String, Value>> {
    let root = state.as_object()?;
    if tray {
        root.get("trayIcons")?.as_object()
    } else {
        Some(root)
    }
}

fn scope_mut(state: &mut Value, tray: bool) -> &mut Map<String, Value> {
    let root = state.as_object_mut().expect("state is an object");
    if tray {
        map_section_mut(root, "trayIcons")
    } else {
        root
    }
}

fn scope_string(state: &Value, tray: bool, section: &str, key: &str) -> Option<String> {
    scope_ref(state, tray).and_then(|scope| map_get_string(scope, section, key))
}

fn section_keys(state: &Value, tray: bool, section: &str) -> Vec<String> {
    let mut keys: Vec<String> = scope_ref(state, tray)
        .and_then(|scope| scope.get(section))
        .and_then(Value::as_object)
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort_by(|a, b| {
        a.to_lowercase()
            .cmp(&b.to_lowercase())
            .then_with(|| a.cmp(b))
    });
    keys
}

fn scale_for(state: &Value, tray: bool, key: &str) -> f64 {
    scope_ref(state, tray)
        .and_then(|scope| scope.get("scales"))
        .and_then(Value::as_object)
        .and_then(|scales| scales.get(key))
        .and_then(Value::as_f64)
        .unwrap_or(1.0)
}

/// Copy every referenced local icon into `library-assets` so later edits of
/// the original files cannot change a saved state.
fn freeze_state(paths: &Paths, state: &Value) -> Result<Value, BoxError> {
    let mut frozen = state.clone();
    if !frozen.is_object() {
        frozen = Value::Object(Map::new());
    }
    for tray in [false, true] {
        let mut keys: BTreeSet<String> = section_keys(&frozen, tray, "overrides")
            .into_iter()
            .collect();
        keys.extend(section_keys(&frozen, tray, "sources"));
        for key in keys {
            let override_value = scope_string(&frozen, tray, "overrides", &key);
            let source = scope_string(&frozen, tray, "sources", &key)
                .filter(|value| !value.trim().is_empty())
                .or_else(|| override_value.clone());
            match source.filter(|value| !value.trim().is_empty()) {
                Some(source) => {
                    let pinned_source = pin_value(paths, &source)?;
                    let pinned_override = match &override_value {
                        Some(value) if !value.trim().is_empty() => Some(pin_value(paths, value)?),
                        _ => None,
                    };
                    let scope = scope_mut(&mut frozen, tray);
                    map_set_string(scope, "sources", &key, &pinned_source);
                    match pinned_override {
                        Some(value) => map_set_string(scope, "overrides", &key, &value),
                        None => map_remove(scope, "overrides", &key),
                    }
                }
                None => {
                    let scope = scope_mut(&mut frozen, tray);
                    map_remove(scope, "overrides", &key);
                    map_remove(scope, "sources", &key);
                }
            }
        }
    }
    Ok(frozen)
}

fn history_items(paths: &Paths) -> Result<Vec<Value>, BoxError> {
    let path = data_file(paths, "history");
    let value = read_json(&path, Value::Array(Vec::new()))?;
    match value {
        Value::Array(items) => {
            if items
                .iter()
                .any(|item| !item.get("state").map(Value::is_object).unwrap_or(false))
            {
                return error(format!(
                    "Повреждён файл данных Iconize {}: неверная запись истории",
                    path.display()
                ));
            }
            Ok(items)
        }
        _ => error(format!(
            "Повреждён файл данных Iconize {}: неверная структура",
            path.display()
        )),
    }
}

fn write_history(paths: &Paths, items: &[Value]) -> Result<(), BoxError> {
    let start = items.len().saturating_sub(HISTORY_LIMIT);
    write_json(
        &data_file(paths, "history"),
        &Value::Array(items[start..].to_vec()),
    )
}

fn write_marker(paths: &Paths, key: &Value, state: &Value) -> Result<(), BoxError> {
    let mut marker = Map::new();
    marker.insert("key".to_owned(), key.clone());
    marker.insert("state".to_owned(), state.clone());
    write_json(&data_file(paths, "history-current"), &Value::Object(marker))
}

fn update_current_marker(paths: &Paths) -> Result<(), BoxError> {
    let config = load_config(paths)?;
    let state = state_of(&config);
    let frozen = freeze_state(paths, &state)?;
    write_marker(paths, &state, &frozen)
}

fn entry_id(item: &Value) -> String {
    let bytes = serde_json::to_vec(&sort_value(item)).unwrap_or_default();
    sha256_hex(&bytes)[..16].to_owned()
}

fn count_overrides(state: &Value) -> usize {
    [false, true]
        .iter()
        .map(|tray| section_keys(state, *tray, "overrides").len())
        .sum()
}

/// History entries, newest first.
pub fn history(paths: &Paths) -> Result<Vec<HistoryEntry>, BoxError> {
    let items = history_items(paths)?;
    Ok(items
        .iter()
        .rev()
        .map(|item| HistoryEntry {
            id: entry_id(item),
            title: format!(
                "Иконок: {}",
                item.get("state").map(count_overrides).unwrap_or_default()
            ),
            created_at: item
                .get("time")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        })
        .collect())
}

fn validate_state(state: &Value) -> Result<(), BoxError> {
    let root = match state.as_object() {
        Some(root) => root,
        None => return error("Некорректное сохранённое состояние"),
    };
    for key in ["overrides", "sources", "scales", "trayIcons"] {
        if let Some(value) = root.get(key) {
            if !value.is_object() {
                return error(format!("Некорректный раздел состояния: {key}"));
            }
        }
    }
    if let Some(tray) = root.get("trayIcons").and_then(Value::as_object) {
        for key in ["overrides", "sources", "scales"] {
            if let Some(value) = tray.get(key) {
                if !value.is_object() {
                    return error(format!("Некорректный раздел состояния: trayIcons.{key}"));
                }
            }
        }
    }
    Ok(())
}

fn rollback_sync(paths: &Paths, previous: &Config) {
    let mut copy = previous.clone();
    let _ = sync(&mut copy, paths);
}

struct PreparedIcon {
    tray: bool,
    key: String,
    source: String,
    prepared: String,
}

/// Replace the icon state with `target`, preserving every other config
/// field such as `palette`. Images are prepared and validated before any
/// desktop entry is touched; a failed sync rolls the desktop entries back
/// and leaves the saved config unchanged.
///
/// History ownership: with `record_history`, the transition is recorded
/// exactly once by `core::with_recorded_history`, which collapses into an
/// outer recorded operation such as a GUI batch instead of adding a second
/// entry. Without it (undo), recording is suppressed so undo does not
/// create an entry over itself.
fn restore_state(paths: &Paths, target: Value, record_history: bool) -> Result<(), BoxError> {
    if record_history {
        with_recorded_history(paths, || restore_state_inner(paths, target))?
    } else {
        with_history_suppressed(|| restore_state_inner(paths, target))
    }
}

fn restore_state_inner(paths: &Paths, target: Value) -> Result<(), BoxError> {
    validate_state(&target)?;
    let previous = load_config(paths)?;
    let mut target_state = state_of(&previous);
    if let (Some(root), Some(target_map)) = (target_state.as_object_mut(), target.as_object()) {
        for key in STATE_KEYS {
            if let Some(value) = target_map.get(key) {
                root.insert(key.to_owned(), value.clone());
            }
        }
    }
    validate_state(&target_state)?;

    let mut prepared: Vec<PreparedIcon> = Vec::new();
    let mut removals: Vec<(bool, String)> = Vec::new();
    for tray in [false, true] {
        for key in section_keys(&target_state, tray, "overrides") {
            let value = scope_string(&target_state, tray, "overrides", &key).unwrap_or_default();
            if value.trim().is_empty() {
                removals.push((tray, key));
                continue;
            }
            if key.contains('/')
                || key.contains(char::from(92))
                || key.chars().any(|ch| ch.is_control())
            {
                return error(format!("Некорректный идентификатор приложения: {key}"));
            }
            let source = scope_string(&target_state, tray, "sources", &key)
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| value.clone());
            let scale = scale_for(&target_state, tray, &key);
            let prepared_icon = prepare_icon(&key, &source, scale, paths)?;
            prepared.push(PreparedIcon {
                tray,
                key,
                source,
                prepared: prepared_icon,
            });
        }
    }
    for (tray, key) in removals {
        let scope = scope_mut(&mut target_state, tray);
        map_remove(scope, "overrides", &key);
        map_remove(scope, "sources", &key);
        map_remove(scope, "scales", &key);
    }
    for item in prepared {
        let scope = scope_mut(&mut target_state, item.tray);
        map_set_string(scope, "overrides", &item.key, &item.prepared);
        map_set_string(scope, "sources", &item.key, &item.source);
    }

    let mut updated = previous.clone();
    if let Some(root) = target_state.as_object() {
        for key in STATE_KEYS {
            if let Some(value) = root.get(key) {
                updated.set_value(key, value.clone());
            }
        }
    }
    let errors = sync(&mut updated, paths);
    if !errors.is_empty() {
        rollback_sync(paths, &previous);
        return error(errors.join("; "));
    }
    if let Err(err) = save_config(&updated, paths) {
        rollback_sync(paths, &previous);
        return Err(err);
    }
    update_current_marker(paths)
}

/// Restore the most recent history state. Returns `false` when the history
/// is empty instead of failing.
pub fn undo(paths: &Paths) -> Result<bool, BoxError> {
    let mut items = history_items(paths)?;
    let Some(last) = items.pop() else {
        return Ok(false);
    };
    let state = last.get("state").cloned().unwrap_or(Value::Null);
    restore_state(paths, state, false)?;
    write_history(paths, &items)?;
    Ok(true)
}

fn find_history_item<'a>(items: &'a [Value], id: &str) -> Option<&'a Value> {
    items
        .iter()
        .find(|item| entry_id(item) == id)
        .or_else(|| id.parse::<usize>().ok().and_then(|index| items.get(index)))
}

/// Restore the history entry with the given id from [`history`]. The state
/// being replaced is recorded first, so the restore itself can be undone.
pub fn restore_history(paths: &Paths, id: &str) -> Result<(), BoxError> {
    let items = history_items(paths)?;
    match find_history_item(&items, id)
        .and_then(|item| item.get("state"))
        .cloned()
    {
        Some(state) => restore_state(paths, state, true),
        None => error(format!("Запись истории не найдена: {id}")),
    }
}

fn history_detail_from_item(item: &Value) -> HistoryDetail {
    let state = item.get("state").cloned().unwrap_or(Value::Null);
    let mut entries = Vec::new();
    for tray in [false, true] {
        let mut keys: BTreeSet<String> = BTreeSet::new();
        for section in ["overrides", "sources", "scales"] {
            keys.extend(section_keys(&state, tray, section));
        }
        let mut keys: Vec<String> = keys.into_iter().collect();
        keys.sort_by(|a, b| {
            a.to_lowercase()
                .cmp(&b.to_lowercase())
                .then_with(|| a.cmp(b))
        });
        for app_id in keys {
            entries.push(HistoryAppDetail {
                kind: if tray { "tray" } else { "dock" }.to_owned(),
                icon: scope_string(&state, tray, "overrides", &app_id)
                    .filter(|value| !value.trim().is_empty()),
                source: scope_string(&state, tray, "sources", &app_id)
                    .filter(|value| !value.trim().is_empty()),
                scale: normalize_scale(scale_for(&state, tray, &app_id)).unwrap_or(1.0),
                app_id,
            });
        }
    }
    HistoryDetail {
        id: entry_id(item),
        title: format!("Иконок: {}", count_overrides(&state)),
        created_at: item
            .get("time")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        entries,
    }
}

/// History snapshots with per-app dock/tray details, newest first, with
/// the same ids as [`history`]. A corrupt `history.json` is reported as an error instead of failing.
pub fn history_details(paths: &Paths) -> Result<Vec<HistoryDetail>, BoxError> {
    let items = history_items(paths)?;
    Ok(items.iter().rev().map(history_detail_from_item).collect())
}

/// Restore a single application (`kind` is `"dock"` or `"tray"`) from a
/// history snapshot, leaving every other app as it currently is. The
/// app's override/source/scale (and, for tray, its aliases) are taken
/// from the snapshot; when the snapshot had no entry for the app, its
/// current override is removed, restoring the original icon. App id
/// matching is case-insensitive, and case-variant keys in the current
/// state are collapsed onto the snapshot's spelling. Returns `false`
/// without touching anything when the result would be identical to the
/// current state.
///
/// The transition is recorded exactly once by the core/history layer
/// when the restored state is saved, so the restore can itself be
/// undone. Note also that, like a full restore, every override in
/// the resulting state is re-prepared and synced, so a broken override
/// of another app can still block restoring this one.
pub fn restore_history_app(
    paths: &Paths,
    id: &str,
    kind: &str,
    app_id: &str,
) -> Result<bool, BoxError> {
    let tray = match kind {
        "dock" => false,
        "tray" => true,
        _ => return error(format!("Некорректный вид иконки: {kind}")),
    };
    if app_id.trim().is_empty()
        || app_id.chars().count() > 256
        || app_id.contains('/')
        || app_id.contains(char::from(92))
        || app_id.chars().any(|ch| ch.is_control())
    {
        return error("Некорректный идентификатор приложения");
    }
    let items = history_items(paths)?;
    let state = find_history_item(&items, id)
        .and_then(|item| item.get("state"))
        .cloned()
        .ok_or_else(|| -> BoxError {
            format!("Запись истории не найдена: {id}").into()
        })?;
    validate_state(&state)?;
    let wanted = app_id.to_lowercase();
    let history_key = ["overrides", "sources", "scales"]
        .iter()
        .find_map(|section| {
            scope_ref(&state, tray)
                .and_then(|scope| scope.get(*section))
                .and_then(Value::as_object)
                .and_then(|map| map.keys().find(|key| key.to_lowercase() == wanted).cloned())
        });
    let key = history_key.clone().unwrap_or_else(|| app_id.to_owned());
    let current = state_of(&load_config(paths)?);
    let mut target = current.clone();
    {
        let scope = scope_mut(&mut target, tray);
        for section in ["overrides", "sources", "scales"] {
            if let Some(section_map) = scope.get_mut(section).and_then(Value::as_object_mut) {
                let variants: Vec<String> = section_map
                    .keys()
                    .filter(|existing| existing.to_lowercase() == wanted)
                    .cloned()
                    .collect();
                for variant in variants {
                    section_map.remove(&variant);
                }
            }
            if let Some(history_key) = &history_key {
                if let Some(value) = scope_ref(&state, tray)
                    .and_then(|scope| scope.get(section))
                    .and_then(Value::as_object)
                    .and_then(|map| map.get(history_key))
                    .cloned()
                {
                    map_section_mut(scope, section).insert(key.clone(), value);
                }
            }
        }
    }
    if tray {
        let aliases = state
            .get("tray")
            .and_then(Value::as_object)
            .and_then(|map| {
                map.iter()
                    .find(|(existing, _)| existing.to_lowercase() == wanted)
                    .map(|(_, value)| value.clone())
            });
        let has_current_alias = target
            .get("tray")
            .and_then(Value::as_object)
            .map(|map| map.keys().any(|existing| existing.to_lowercase() == wanted))
            .unwrap_or(false);
        if aliases.is_some() || has_current_alias {
            if let Some(root) = target.as_object_mut() {
                let tray_section = map_section_mut(root, "tray");
                let variants: Vec<String> = tray_section
                    .keys()
                    .filter(|existing| existing.to_lowercase() == wanted)
                    .cloned()
                    .collect();
                for variant in variants {
                    tray_section.remove(&variant);
                }
                if let Some(aliases) = aliases {
                    tray_section.insert(key.clone(), aliases);
                }
            }
        }
    }
    if target == current {
        return Ok(false);
    }
    restore_state(paths, target, true)?;
    Ok(true)
}

fn validate_pack_name(name: &str) -> Result<String, BoxError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return error("Название должно содержать от 1 до 100 символов");
    }
    Ok(name.to_owned())
}

fn packs_map(paths: &Paths) -> Result<Map<String, Value>, BoxError> {
    let value = read_json(&data_file(paths, "packs"), Value::Object(Map::new()))?;
    Ok(match value {
        Value::Object(map) => map,
        _ => Map::new(),
    })
}

fn write_packs(paths: &Paths, map: &Map<String, Value>) -> Result<(), BoxError> {
    write_json(&data_file(paths, "packs"), &Value::Object(map.clone()))
}

/// Saved packs, ordered by name.
pub fn packs(paths: &Paths) -> Result<Vec<Pack>, BoxError> {
    let sorted: BTreeMap<String, Value> = packs_map(paths)?.into_iter().collect();
    let mut result: Vec<Pack> = sorted
        .into_iter()
        .map(|(name, data)| Pack {
            entries: data
                .get("entries")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or_default(),
            name,
        })
        .collect();
    result.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(result)
}

fn stored_pack(paths: &Paths, name: &str) -> Result<Value, BoxError> {
    packs_map(paths)?
        .get(name)
        .cloned()
        .ok_or_else(|| format!("Набор не найден: {name}").into())
}

fn pack_detail_from_value(
    paths: &Paths,
    data: &Value,
    stored_name: Option<&str>,
) -> Result<PackDetail, BoxError> {
    let (inner_name, entries) = validate_pack(data)?;
    let mut details = Vec::with_capacity(entries.len());
    for entry in &entries {
        let app_id = entry
            .get("app_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        // validate_pack has already checked the base64 PNG; pinning it
        // only materialises the thumbnail. A pin failure must not hide
        // the entry from review, so it degrades to no thumbnail.
        let image_path = entry
            .get("image")
            .and_then(Value::as_str)
            .and_then(|image| STANDARD.decode(image).ok())
            .and_then(|raw| pin_bytes(paths, &raw, "png").ok())
            .map(PathBuf::from);
        details.push(PackEntryDetail {
            kind: entry
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            name: entry
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(app_id.as_str())
                .to_owned(),
            scale: entry.get("scale").and_then(Value::as_f64).unwrap_or(1.0),
            app_id,
            image_path,
        });
    }
    Ok(PackDetail {
        name: stored_name.map(str::to_owned).unwrap_or(inner_name),
        entries: details,
    })
}

/// Details of every stored pack, ordered by name like [`packs`], so the
/// GUI can search the collection by pack name, app name or app id (see
/// [`PackDetail::matches_search`]).
/// Individually malformed packs are skipped instead of failing the
/// whole list; a corrupt `packs.json` is reported as an error.
pub fn pack_details(paths: &Paths) -> Result<Vec<PackDetail>, BoxError> {
    let mut result = Vec::new();
    for (name, data) in packs_map(paths)? {
        if let Ok(detail) = pack_detail_from_value(paths, &data, Some(&name)) {
            result.push(detail);
        }
    }
    result.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(result)
}

/// Read and validate a `.iconize` file for import review WITHOUT saving
/// it: `packs.json` is not touched, so cancelling the review leaves the
/// collection unchanged. The only write is pinning entry artwork into
/// `library-assets` for thumbnails, exactly as reviewing a stored pack
/// does. The same 64 MiB limit and validation as [`import_pack`] apply;
/// confirming the import is still `import_pack`, which re-reads the file
/// and returns the actual stored name (suffixed when the name is taken),
/// so the GUI should show that returned name rather than assuming the
/// reviewed one was kept.
pub fn read_pack_file(paths: &Paths, source: &Path) -> Result<PackDetail, BoxError> {
    if fs::metadata(source)?.len() > PACK_LIMIT_BYTES {
        return error("Набор превышает 64 МиБ");
    }
    let bytes = fs::read(source)?;
    let data: Value = serde_json::from_slice(&bytes).map_err(|_| -> BoxError {
        "Некорректный формат набора: не JSON".into()
    })?;
    let detail = pack_detail_from_value(paths, &data, None)?;
    if detail.entries.is_empty() {
        return error("Нельзя импортировать пустой набор: в нём нет иконок");
    }
    Ok(detail)
}

/// Validate an `iconize-pack` document and return its trimmed name and
/// entries with normalized scales. Every malformed field, including a
/// missing or non-string `image`, is a format error, never a panic.
fn validate_pack(data: &Value) -> Result<(String, Vec<Value>), BoxError> {
    let root = match data.as_object() {
        Some(root) => root,
        None => return error("Неизвестный формат набора"),
    };
    if root.get("format").and_then(Value::as_str) != Some("iconize-pack")
        || root.get("version").and_then(Value::as_u64) != Some(1)
    {
        return error("Неизвестный формат набора");
    }
    let name = match root.get("name").and_then(Value::as_str) {
        Some(name) => validate_pack_name(name)?,
        None => return error("Некорректное название набора"),
    };
    let entries = match root.get("entries").and_then(Value::as_array) {
        Some(entries) if entries.len() <= MAX_PACK_ENTRIES => entries,
        Some(_) => return error("Слишком много иконок в наборе"),
        None => return error("Некорректный список иконок набора"),
    };
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    let mut validated = Vec::with_capacity(entries.len());
    for entry in entries {
        let entry = match entry.as_object() {
            Some(entry) => entry,
            None => return error("Некорректная запись набора"),
        };
        let kind = match entry.get("kind").and_then(Value::as_str) {
            Some(kind @ ("dock" | "tray")) => kind,
            _ => return error("Некорректная запись набора"),
        };
        let app_id = match entry.get("app_id").and_then(Value::as_str) {
            Some(app_id)
                if !app_id.is_empty()
                    && app_id.chars().count() <= 256
                    && !app_id.contains('/')
                    && !app_id.contains(char::from(92))
                    && !app_id.chars().any(|ch| ch.is_control()) =>
            {
                app_id
            }
            _ => return error("Некорректный идентификатор приложения"),
        };
        if !seen.insert((kind.to_owned(), app_id.to_lowercase())) {
            return error(format!("Повторяющееся приложение в наборе: {app_id}"));
        }
        if !matches!(entry.get("name"), Some(Value::String(_))) {
            return error("Некорректное имя приложения");
        }
        let scale = match entry.get("scale") {
            None => 1.0,
            Some(value) => match value.as_f64() {
                Some(scale) => scale,
                None => return error("Некорректный масштаб иконки"),
            },
        };
        let normalized = normalize_scale(scale)?;
        if (normalized - scale).abs() > 0.000_000_1 {
            return error("Масштаб вне диапазона");
        }
        let image = match entry.get("image") {
            None => {
                return error(format!(
                    "Некорректный формат набора: у записи {app_id} отсутствует image"
                ))
            }
            Some(Value::String(image)) => image,
            Some(_) => {
                return error(format!(
                    "Некорректный формат набора: image записи {app_id} должен быть строкой base64"
                ))
            }
        };
        let raw = STANDARD.decode(image).map_err(|_| -> BoxError {
            format!("Некорректный формат набора: image записи {app_id} не является base64").into()
        })?;
        if raw.len() > MAX_PNG_BYTES {
            return error("Слишком большая иконка в наборе");
        }
        let dimensions =
            image::ImageReader::with_format(Cursor::new(&raw), image::ImageFormat::Png)
                .into_dimensions()
                .map_err(|_| -> BoxError {
                    format!("Некорректный формат набора: image записи {app_id} не является PNG")
                        .into()
                })?;
        if dimensions.0 == 0
            || dimensions.1 == 0
            || dimensions.0 > MAX_PNG_DIMENSION
            || dimensions.1 > MAX_PNG_DIMENSION
        {
            return error("Ожидается PNG до 2048 пикселей");
        }
        image::load_from_memory_with_format(&raw, image::ImageFormat::Png).map_err(
            |_| -> BoxError {
                format!("Некорректный формат набора: повреждён PNG записи {app_id}").into()
            },
        )?;
        let mut entry = entry.clone();
        entry.insert(
            "scale".to_owned(),
            serde_json::Number::from_f64(normalized)
                .map(Value::Number)
                .unwrap_or_else(|| Value::from(1)),
        );
        validated.push(Value::Object(entry));
    }
    Ok((name, validated))
}

fn normalized_pack(data: &Value) -> Result<(String, Value), BoxError> {
    let (name, entries) = validate_pack(data)?;
    let mut pack = Map::new();
    pack.insert(
        "format".to_owned(),
        Value::String("iconize-pack".to_owned()),
    );
    pack.insert("version".to_owned(), Value::from(1));
    pack.insert("name".to_owned(), Value::String(name.clone()));
    pack.insert("entries".to_owned(), Value::Array(entries));
    Ok((name, Value::Object(pack)))
}

/// Build a validated pack document from the current icon state. With
/// `selected`, only the listed `(tray, lower-cased app id)` overrides are
/// included; selected apps without an override contribute no entry.
/// Nothing is written here.
fn build_pack(
    paths: &Paths,
    name: &str,
    selected: Option<&BTreeSet<(bool, String)>>,
) -> Result<(Value, usize), BoxError> {
    let config = load_config(paths)?;
    let state = state_of(&config);
    let is_selected = |tray: bool, key: &String| {
        selected.is_none_or(|selected| selected.contains(&(tray, key.to_lowercase())))
    };
    let dock_keys: Vec<String> = section_keys(&state, false, "overrides")
        .into_iter()
        .filter(|key| is_selected(false, key))
        .collect();
    let tray_keys: Vec<String> = section_keys(&state, true, "overrides")
        .into_iter()
        .filter(|key| is_selected(true, key))
        .collect();
    // Only look up names that are actually needed. In particular the tray
    // is not queried at all for a dock-only pack.
    let desktop_names = if dock_keys.is_empty() {
        BTreeMap::new()
    } else {
        desktop_app_names(paths)
    };
    let tray_names = if tray_keys.is_empty() {
        BTreeMap::new()
    } else {
        live_tray_names(paths, &config)
    };
    let mut entries: Vec<Value> = Vec::new();
    for (tray, keys) in [(false, dock_keys), (true, tray_keys)] {
        for key in keys {
            if entries.len() >= MAX_PACK_ENTRIES {
                return error("Слишком много иконок в наборе");
            }
            let override_value = scope_string(&state, tray, "overrides", &key);
            let source = scope_string(&state, tray, "sources", &key);
            // Prefer the original artwork: the override may already be a
            // scaled render, and the pack stores the scale separately, so
            // packing the render would apply the scale twice on apply.
            // A bare value is a theme icon name, as in Python's pack().
            let mut candidates: Vec<PathBuf> = Vec::new();
            for value in [source, override_value].into_iter().flatten() {
                let path = if is_url(&value) {
                    match download_url(&value, paths) {
                        Ok(path) => path,
                        Err(_) => continue,
                    }
                } else if !value.contains('/') {
                    match crate::core::locate_theme_icon(&value, paths) {
                        Some(path) => path,
                        None => continue,
                    }
                } else {
                    let path = expand_user(&value);
                    if path.is_file() {
                        path
                    } else {
                        continue;
                    }
                };
                if !candidates.contains(&path) {
                    candidates.push(path);
                }
            }
            let mut decoded = None;
            for candidate in &candidates {
                if let Ok(frame) = crate::core::icon_frame(candidate, paths) {
                    decoded = Some(frame);
                    break;
                }
            }
            let frame = match decoded {
                Some(frame) => frame,
                None => return error(format!("Не найдена иконка: {key}")),
            };
            let image = image::DynamicImage::ImageRgba8(frame)
                .thumbnail(MAX_PNG_DIMENSION, MAX_PNG_DIMENSION);
            let mut bytes: Vec<u8> = Vec::new();
            image.write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)?;
            if bytes.len() > MAX_PNG_BYTES {
                return error("Слишком большая иконка в наборе");
            }
            let scale = normalize_scale(scale_for(&state, tray, &key))?;
            let mut entry = Map::new();
            entry.insert(
                "kind".to_owned(),
                Value::String(if tray { "tray" } else { "dock" }.to_owned()),
            );
            let display_name = pack_entry_name(tray, &key, &desktop_names, &tray_names);
            entry.insert("app_id".to_owned(), Value::String(key));
            entry.insert("name".to_owned(), Value::String(display_name));
            entry.insert(
                "scale".to_owned(),
                serde_json::Number::from_f64(scale)
                    .map(Value::Number)
                    .unwrap_or_else(|| Value::from(1)),
            );
            entry.insert("image".to_owned(), Value::String(STANDARD.encode(bytes)));
            entries.push(Value::Object(entry));
        }
    }
    let mut pack = Map::new();
    pack.insert(
        "format".to_owned(),
        Value::String("iconize-pack".to_owned()),
    );
    pack.insert("version".to_owned(), Value::from(1));
    pack.insert("name".to_owned(), Value::String(name.to_owned()));
    let count = entries.len();
    pack.insert("entries".to_owned(), Value::Array(entries));
    let (_, pack) = normalized_pack(&Value::Object(pack))?;
    Ok((pack, count))
}

/// Save the current icon state as a pack under `name`, replacing any pack
/// already stored under that exact name.
pub fn save_pack(paths: &Paths, name: &str) -> Result<(), BoxError> {
    let name = validate_pack_name(name)?;
    let (pack, count) = build_pack(paths, &name, None)?;
    if count == 0 {
        return error("Нельзя сохранить пустой набор: нет пользовательских иконок");
    }
    let mut map = packs_map(paths)?;
    map.insert(name, pack);
    write_packs(paths, &map)
}

/// Save a pack containing only the selected applications' current
/// overrides, for a batch-save checklist. Unlike [`save_pack`], an
/// already-used name is rejected case-insensitively instead of replacing
/// the existing pack, and an empty selection (or one where no selected
/// app has an override) is an error. Selected apps without an override
/// are skipped; the returned count says how many entries were actually
/// saved, so the GUI can tell the user if it is less than the selection.
/// On error nothing is written.
pub fn save_pack_selected(
    paths: &Paths,
    name: &str,
    selected: &[PackSelection],
) -> Result<usize, BoxError> {
    let name = validate_pack_name(name)?;
    if selected.is_empty() {
        return error("Для набора нужно выбрать хотя бы одно приложение");
    }
    let mut wanted: BTreeSet<(bool, String)> = BTreeSet::new();
    for selection in selected {
        let tray = if selection.kind.eq_ignore_ascii_case("dock") {
            false
        } else if selection.kind.eq_ignore_ascii_case("tray") {
            true
        } else {
            return error(format!("Некорректный вид иконки: {}", selection.kind));
        };
        let app_id = selection.app_id.trim();
        if app_id.is_empty()
            || app_id.chars().count() > 256
            || app_id.contains('/')
            || app_id.contains(char::from(92))
            || app_id.chars().any(|ch| ch.is_control())
        {
            return error(format!(
                "Некорректный идентификатор приложения: {}",
                selection.app_id
            ));
        }
        wanted.insert((tray, app_id.to_lowercase()));
    }
    let mut map = packs_map(paths)?;
    if map
        .keys()
        .any(|existing| existing.trim().to_lowercase() == name.to_lowercase())
    {
        return error("Такое название уже есть");
    }
    let (pack, count) = build_pack(paths, &name, Some(&wanted))?;
    if count == 0 {
        return error("Для набора нужна хотя бы одна заменённая иконка");
    }
    map.insert(name, pack);
    write_packs(paths, &map)?;
    Ok(count)
}

fn entry_selected(selected: Option<&[String]>, kind: &str, app_id: &str) -> bool {
    match selected {
        None => true,
        Some(selected) => selected.iter().any(|item| {
            item.eq_ignore_ascii_case(app_id)
                || item.eq_ignore_ascii_case(&format!("{kind}:{app_id}"))
        }),
    }
}

fn valid_pack_app_id(app_id: &str) -> bool {
    !app_id.is_empty()
        && app_id.chars().count() <= 256
        && !app_id.contains('/')
        && !app_id.contains(char::from(92))
        && !app_id.chars().any(|ch| ch.is_control())
}

struct ResolvedPackAssignment {
    entry_index: usize,
    app_id: String,
    name: String,
}

/// Apply already-validated assignments as one state restore, so the
/// whole pack lands as exactly one history entry. Callers validate
/// every assignment before this runs: nothing is pinned or written
/// for a pack that is going to be rejected.
fn apply_pack_entries(
    paths: &Paths,
    entries: &[Value],
    assignments: &[ResolvedPackAssignment],
) -> Result<usize, BoxError> {
    let mut target = state_of(&load_config(paths)?);
    let mut applied = 0usize;
    for assignment in assignments {
        let entry = &entries[assignment.entry_index];
        let kind = entry
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let tray = kind == "tray";
        let raw = STANDARD
            .decode(
                entry
                    .get("image")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )
            .map_err(|_| -> BoxError {
                format!(
                    "Некорректный формат набора: image записи {}",
                    assignment.app_id
                )
                .into()
            })?;
        let pinned = pin_bytes(paths, &raw, "png")?;
        let scale = entry.get("scale").and_then(Value::as_f64).unwrap_or(1.0);
        {
            let scope = scope_mut(&mut target, tray);
            map_section_mut(scope, "overrides");
            map_section_mut(scope, "sources");
            map_section_mut(scope, "scales");
            map_set_string(scope, "overrides", &assignment.app_id, &pinned);
            map_set_string(scope, "sources", &assignment.app_id, &pinned);
            map_section_mut(scope, "scales").insert(
                assignment.app_id.clone(),
                serde_json::Number::from_f64(scale)
                    .map(Value::Number)
                    .unwrap_or_else(|| Value::from(1)),
            );
        }
        if tray {
            let aliases = tray_alias_values(&assignment.app_id, &assignment.name);
            if let Some(root) = target.as_object_mut() {
                let tray_section = map_section_mut(root, "tray");
                // Drop case-variant keys so one app never ends up with two
                // alias lists that differ only by letter case.
                let variants: Vec<String> = tray_section
                    .keys()
                    .filter(|key| {
                        key.as_str() != assignment.app_id
                            && key.to_lowercase() == assignment.app_id.to_lowercase()
                    })
                    .cloned()
                    .collect();
                for variant in variants {
                    tray_section.remove(&variant);
                }
                tray_section.insert(assignment.app_id.clone(), Value::Array(aliases));
            }
        }
        applied += 1;
    }
    if applied == 0 {
        return Ok(0);
    }
    restore_state(paths, target, true)?;
    Ok(applied)
}

/// Apply a saved pack. With `selected`, only entries whose app id (or
/// `kind:app_id`) is listed are applied. Returns how many entries were
/// applied; applying nothing changes nothing and records no history.
pub fn apply_pack(
    paths: &Paths,
    name: &str,
    selected: Option<&[String]>,
) -> Result<usize, BoxError> {
    let (_, entries) = validate_pack(&stored_pack(paths, name)?)?;
    if entries.is_empty() {
        return error("Нельзя применить пустой набор: в нём нет иконок");
    }
    let assignments: Vec<ResolvedPackAssignment> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            let kind = entry
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let app_id = entry
                .get("app_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            entry_selected(selected, kind, app_id)
        })
        .map(|(entry_index, entry)| ResolvedPackAssignment {
            entry_index,
            app_id: entry
                .get("app_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            name: entry
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        })
        .collect();
    apply_pack_entries(paths, &entries, &assignments)
}

/// Apply a saved pack with entries remapped onto other applications,
/// as chosen in the pack review screen. Entries without an assignment
/// are skipped. Every assignment is validated before anything is
/// written: the entry must exist, one entry may be assigned only once,
/// one application may receive only one icon per kind, and a dock
/// target must be an installed application (its canonical id and name
/// are used). Tray targets come from the live tray snapshot, so they
/// are taken as given, with `name` feeding the tray aliases. Returns
/// how many entries were applied, as one history entry.
pub fn apply_pack_mapped(
    paths: &Paths,
    name: &str,
    assignments: &[PackAssignment],
) -> Result<usize, BoxError> {
    let (_, entries) = validate_pack(&stored_pack(paths, name)?)?;
    if entries.is_empty() {
        return error("Нельзя применить пустой набор: в нём нет иконок");
    }
    let mut seen_entries: BTreeSet<usize> = BTreeSet::new();
    let mut seen_targets: BTreeSet<(String, String)> = BTreeSet::new();
    let mut dock_apps = None;
    let mut resolved: Vec<ResolvedPackAssignment> = Vec::with_capacity(assignments.len());
    for assignment in assignments {
        let entry = match entries.get(assignment.entry_index) {
            Some(entry) => entry,
            None => {
                return error(format!(
                    "Некорректная запись набора: {}",
                    assignment.entry_index
                ))
            }
        };
        if !seen_entries.insert(assignment.entry_index) {
            return error("Одна иконка набора назначена несколько раз");
        }
        let kind = entry
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let target_id = assignment.app_id.trim();
        if !valid_pack_app_id(target_id) {
            return error(format!(
                "Некорректный идентификатор приложения: {}",
                assignment.app_id
            ));
        }
        let (app_id, app_name) = if kind == "dock" {
            let apps = dock_apps.get_or_insert_with(|| list_apps(paths));
            match apps
                .iter()
                .find(|app| app.app_id.eq_ignore_ascii_case(target_id))
            {
                Some(app) => (app.app_id.clone(), app.name.clone()),
                None => return error(format!("Приложение не установлено: {target_id}")),
            }
        } else if assignment.name.trim().is_empty() {
            (target_id.to_owned(), target_id.to_owned())
        } else {
            (target_id.to_owned(), assignment.name.trim().to_owned())
        };
        if !seen_targets.insert((kind.to_owned(), app_id.to_lowercase())) {
            return error("Одно приложение назначено нескольким иконкам");
        }
        resolved.push(ResolvedPackAssignment {
            entry_index: assignment.entry_index,
            app_id,
            name: app_name,
        });
    }
    apply_pack_entries(paths, &entries, &resolved)
}

pub fn delete_pack(paths: &Paths, name: &str) -> Result<(), BoxError> {
    let mut map = packs_map(paths)?;
    if map.remove(name).is_none() {
        return error(format!("Набор не найден: {name}"));
    }
    write_packs(paths, &map)
}

pub fn export_pack(paths: &Paths, name: &str, destination: &Path) -> Result<(), BoxError> {
    let (_, pack) = normalized_pack(&stored_pack(paths, name)?)?;
    if pack
        .get("entries")
        .and_then(Value::as_array)
        .map(|entries| entries.is_empty())
        .unwrap_or(true)
    {
        return error("Нельзя экспортировать пустой набор: в нём нет иконок");
    }
    let bytes = serde_json::to_vec(&sort_value(&pack))?;
    if bytes.len() as u64 > PACK_LIMIT_BYTES {
        return error("Набор превышает 64 МиБ");
    }
    publish(destination, &bytes, 0o600)?;
    Ok(())
}

fn unique_pack_name(map: &Map<String, Value>, name: &str) -> String {
    let taken = |candidate: &str| {
        map.keys()
            .any(|existing| existing.eq_ignore_ascii_case(candidate))
    };
    if !taken(name) {
        return name.to_owned();
    }
    for suffix in 2.. {
        let tail = format!(" ({suffix})");
        let keep = 100usize.saturating_sub(tail.chars().count());
        let base: String = name.chars().take(keep).collect();
        let candidate = format!("{}{tail}", base.trim_end());
        if !taken(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

/// Import a `.iconize` file. If the pack name is already taken, the pack
/// is stored under a unique suffixed name, which is returned.
pub fn import_pack(paths: &Paths, source: &Path) -> Result<String, BoxError> {
    if fs::metadata(source)?.len() > PACK_LIMIT_BYTES {
        return error("Набор превышает 64 МиБ");
    }
    let bytes = fs::read(source)?;
    let data: Value = serde_json::from_slice(&bytes).map_err(|_| -> BoxError {
        "Некорректный формат набора: не JSON".into()
    })?;
    let (name, mut pack) = normalized_pack(&data)?;
    if pack
        .get("entries")
        .and_then(Value::as_array)
        .map(|entries| entries.is_empty())
        .unwrap_or(true)
    {
        return error("Нельзя импортировать пустой набор: в нём нет иконок");
    }
    let mut map = packs_map(paths)?;
    let actual = unique_pack_name(&map, &name);
    if let Some(root) = pack.as_object_mut() {
        root.insert("name".to_owned(), Value::String(actual.clone()));
    }
    map.insert(actual.clone(), pack);
    write_packs(paths, &map)?;
    Ok(actual)
}

fn favorite_items(paths: &Paths) -> Result<Vec<Value>, BoxError> {
    let path = data_file(paths, "favorites");
    let value = read_json(&path, Value::Array(Vec::new()))?;
    match value {
        Value::Array(items) => {
            if items.iter().any(|item| {
                !item
                    .get("path")
                    .and_then(Value::as_str)
                    .map(|path| !path.is_empty())
                    .unwrap_or(false)
            }) {
                return error(format!(
                    "Повреждён файл данных Iconize {}: неверная запись избранного",
                    path.display()
                ));
            }
            Ok(items)
        }
        _ => error(format!(
            "Повреждён файл данных Iconize {}: неверная структура",
            path.display()
        )),
    }
}

/// Favorites including the stored `author` attribution. Legacy entries
/// without an `author` field read back with an empty author; a corrupt
/// `favorites.json` yields an empty list.
pub fn favorites(paths: &Paths) -> Result<Vec<Favorite>, BoxError> {
    Ok(favorites_detailed(paths)?
        .into_iter()
        .map(|item| Favorite {
            path: item.path,
            title: item.title,
            source: item.source,
        })
        .collect())
}

pub fn favorites_detailed(paths: &Paths) -> Result<Vec<FavoriteDetail>, BoxError> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut result = Vec::new();
    for item in favorite_items(paths)? {
        let path = item
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if !seen.insert(path.clone()) {
            continue;
        }
        result.push(FavoriteDetail {
            path,
            title: item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            source: item
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            author: item
                .get("author")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        });
    }
    Ok(result)
}

/// Add an icon to favorites, keeping a pinned local copy in
/// `library-assets` so it survives removal of the original file or the
/// download cache. Adding the same icon again keeps the first entry,
/// including its recorded source and author.
pub fn add_favorite(paths: &Paths, value: &str, title: &str, source: &str) -> Result<(), BoxError> {
    add_favorite_with_author(paths, value, title, source, "")
}

pub fn add_favorite_with_author(
    paths: &Paths,
    value: &str,
    title: &str,
    source: &str,
    author: &str,
) -> Result<(), BoxError> {
    let value = value.trim();
    if value.is_empty() {
        return error("Некорректный путь иконки");
    }
    let path = if is_url(value) {
        let host = value
            .split_once("://")
            .map(|(_, rest)| rest.split(['/', '?', '#', ':']).next().unwrap_or(""))
            .unwrap_or("");
        if host.is_empty()
            || value
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return error(format!("Некорректный URL иконки: {value}"));
        }
        let downloaded = crate::core::download_url(value, paths)?;
        crate::core::decode_file_to_rgba(&downloaded).map_err(|_| -> BoxError {
            format!("Не удалось прочитать иконку: {value}").into()
        })?;
        pin_value(paths, &downloaded.to_string_lossy())?
    } else {
        let local = expand_user(value);
        if !local.is_file() {
            return error(format!("Файл иконки не найден: {value}"));
        }
        image::ImageReader::open(&local)
            .and_then(|reader| reader.decode().map_err(std::io::Error::other))
            .map_err(|_| -> BoxError {
                format!("Не удалось прочитать иконку: {value}").into()
            })?;
        pin_value(paths, value)?
    };
    let source = if source.is_empty() && is_url(value) {
        value
    } else {
        source
    };
    let mut items = favorite_items(paths)?;
    if !items
        .iter()
        .any(|item| item.get("path").and_then(Value::as_str) == Some(path.as_str()))
    {
        let mut item = Map::new();
        item.insert("path".to_owned(), Value::String(path));
        item.insert(
            "title".to_owned(),
            Value::String(if title.trim().is_empty() {
                "Иконка".to_owned()
            } else {
                title.to_owned()
            }),
        );
        item.insert("source".to_owned(), Value::String(source.to_owned()));
        item.insert("author".to_owned(), Value::String(author.to_owned()));
        items.push(Value::Object(item));
    }
    write_json(&data_file(paths, "favorites"), &Value::Array(items))
}

/// Resolve `~`, a relative path and symlinks where possible. A path that
/// cannot be canonicalized (for example, the original file was deleted)
/// is still returned in absolute form for exact comparison.
fn resolved_path(value: &str) -> PathBuf {
    let path = expand_user(value.trim());
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|current| current.join(&path))
            .unwrap_or(path)
    };
    fs::canonicalize(&path).unwrap_or(path)
}

fn file_sha256(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let mut file = fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 8192];
    loop {
        match std::io::Read::read(&mut file, &mut buffer) {
            Ok(0) => break,
            Ok(read) => hasher.update(&buffer[..read]),
            Err(_) => return None,
        }
    }
    Some(
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

/// A favorite matches the pinned path shown by `favorites`, and also the
/// original local file it was added from. The original path is deliberately
/// not stored in `source` or `author`: those fields keep their attribution
/// meaning. Instead the pinned file name already contains the SHA-256 of
/// its contents, so the original file is recognized by content. Legacy
/// entries pointing at a non-pinned file are recognized the same way.
fn favorite_matches(
    stored: &str,
    supplied: &str,
    resolved_supplied: &Path,
    supplied_hash: Option<&str>,
) -> bool {
    if stored == supplied.trim() || resolved_path(stored) == resolved_supplied {
        return true;
    }
    let Some(hash) = supplied_hash else {
        return false;
    };
    if Path::new(stored).file_stem().and_then(|stem| stem.to_str()) == Some(hash) {
        return true;
    }
    file_sha256(&resolved_path(stored)).as_deref() == Some(hash)
}

/// Remove a favorite by its pinned `library-assets` path or by the original
/// local path it was added from (`~`, relative and symlinked paths are
/// resolved). Removing an unknown path is an error and leaves the file
/// untouched, so callers never report a removal that did not happen.
pub fn remove_favorite(paths: &Paths, path: &str) -> Result<(), BoxError> {
    let resolved = resolved_path(path);
    let supplied_hash = file_sha256(&resolved);
    let before = favorite_items(paths)?;
    let before_len = before.len();
    let items: Vec<Value> = before
        .into_iter()
        .filter(|item| {
            item.get("path")
                .and_then(Value::as_str)
                .map(|stored| !favorite_matches(stored, path, &resolved, supplied_hash.as_deref()))
                .unwrap_or(true)
        })
        .collect();
    if items.len() == before_len {
        return error(format!("Избранное не найдено: {path}"));
    }
    write_json(&data_file(paths, "favorites"), &Value::Array(items))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_paths(name: &str) -> (TempDir, Paths) {
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "iconize-library-test-{}-{name}-{unique}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let data = root.join("data/iconize");
        let paths = Paths {
            config: root.join("config/iconize/config.json"),
            icons: data.join("icons"),
            data,
            cache: root.join("cache"),
            user_apps: root.join("data/applications"),
            search_dirs: vec![root.join("search")],
            theme_roots: vec![root.join("themes")],
        };
        for dir in [
            paths.config.parent().unwrap(),
            &paths.data,
            &paths.icons,
            &paths.cache,
            &paths.user_apps,
            &paths.search_dirs[0],
            &paths.theme_roots[0],
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(
            paths.search_dirs[0].join("zen.desktop"),
            "[Desktop Entry]\nType=Application\nName=Zen\nExec=zen\nIcon=zen\n",
        )
        .unwrap();
        (TempDir(root), paths)
    }

    fn write_png(path: &Path) {
        image::RgbaImage::from_pixel(16, 16, image::Rgba([255, 0, 0, 255]))
            .save(path)
            .unwrap();
    }

    fn png_base64() -> String {
        let mut bytes: Vec<u8> = Vec::new();
        image::RgbaImage::from_pixel(16, 16, image::Rgba([255, 0, 0, 255]))
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        STANDARD.encode(bytes)
    }

    fn config_with_icon(paths: &Paths, icon: &Path, scale: f64) -> Config {
        let mut config = Config::default();
        let icon = icon.to_string_lossy().into_owned();
        config.set_string("overrides", "zen", &icon);
        config.set_string("sources", "zen", &icon);
        config
            .section_mut("scales")
            .insert("zen".to_owned(), Value::from(scale));
        with_history_suppressed(|| save_config(&config, paths)).unwrap();
        config
    }

    fn config_with_scale(scale: f64) -> Config {
        let mut config = Config::default();
        config
            .section_mut("scales")
            .insert("zen".to_owned(), Value::from(scale));
        config
    }

    fn pack_entry(app_id: &str, image: Option<Value>) -> Value {
        let mut entry = Map::new();
        entry.insert("kind".to_owned(), Value::String("dock".to_owned()));
        entry.insert("app_id".to_owned(), Value::String(app_id.to_owned()));
        entry.insert("name".to_owned(), Value::String(app_id.to_owned()));
        entry.insert("scale".to_owned(), Value::from(1));
        if let Some(image) = image {
            entry.insert("image".to_owned(), image);
        }
        Value::Object(entry)
    }

    fn pack_value(entries: Vec<Value>) -> Value {
        let mut pack = Map::new();
        pack.insert(
            "format".to_owned(),
            Value::String("iconize-pack".to_owned()),
        );
        pack.insert("version".to_owned(), Value::from(1));
        pack.insert("name".to_owned(), Value::String("Night".to_owned()));
        pack.insert("entries".to_owned(), Value::Array(entries));
        Value::Object(pack)
    }

    fn stored_pack_detail(paths: &Paths, name: &str) -> PackDetail {
        pack_details(paths)
            .unwrap()
            .into_iter()
            .find(|pack| pack.name.eq_ignore_ascii_case(name))
            .unwrap()
    }

    #[test]
    fn save_records_history_and_undo() {
        let (dir, paths) = temp_paths("undo");
        let icon = dir.0.join("icon.png");
        write_png(&icon);
        let previous = Config::default();
        with_history_suppressed(|| save_config(&previous, &paths)).unwrap();
        let mut current = Config::default();
        let icon_text = icon.to_string_lossy().into_owned();
        current.set_string("overrides", "zen", &icon_text);
        current.set_string("sources", "zen", &icon_text);
        current
            .section_mut("scales")
            .insert("zen".to_owned(), Value::from(1.2));
        save_config(&current, &paths).unwrap();
        assert_eq!(history(&paths).unwrap().len(), 1);
        assert!(undo(&paths).unwrap());
        assert!(load_config(&paths).unwrap().keys("overrides").is_empty());
        assert!(!undo(&paths).unwrap());
    }

    #[test]
    fn history_is_limited_to_forty() {
        let (_dir, paths) = temp_paths("limit");
        with_history_suppressed(|| save_config(&Config::default(), &paths)).unwrap();
        for step in 0..45 {
            let current = config_with_scale(0.51 + step as f64 * 0.01);
            save_config(&current, &paths).unwrap();
        }
        assert_eq!(history(&paths).unwrap().len(), HISTORY_LIMIT);
    }

    #[test]
    fn save_apply_and_delete_pack() {
        let (dir, paths) = temp_paths("pack");
        let icon = dir.0.join("icon.png");
        write_png(&icon);
        config_with_icon(&paths, &icon, 1.3);
        save_pack(&paths, "Night").unwrap();
        assert_eq!(
            packs(&paths).unwrap(),
            vec![Pack {
                name: "Night".to_owned(),
                entries: 1
            }]
        );
        with_history_suppressed(|| save_config(&Config::default(), &paths)).unwrap();
        assert_eq!(apply_pack(&paths, "Night", None).unwrap(), 1);
        let config = load_config(&paths).unwrap();
        let scale = config
            .value("scales")
            .and_then(Value::as_object)
            .and_then(|scales| scales.get("zen"))
            .and_then(Value::as_f64)
            .unwrap();
        assert_eq!(scale, 1.3);
        let applied = config.get_string("overrides", "zen").unwrap();
        assert!(Path::new(&applied).exists());
        delete_pack(&paths, "Night").unwrap();
        assert!(packs(&paths).unwrap().is_empty());
        assert!(delete_pack(&paths, "Night").is_err());
    }

    #[test]
    fn empty_pack_is_rejected_without_replacing_anything() {
        let (dir, paths) = temp_paths("empty-pack");
        assert!(save_pack(&paths, "Empty").is_err());
        assert!(packs(&paths).unwrap().is_empty());

        let mut stored = Map::new();
        stored.insert("Empty".to_owned(), pack_value(Vec::new()));
        write_packs(&paths, &stored).unwrap();
        assert!(apply_pack(&paths, "Empty", None).is_err());
        assert!(export_pack(&paths, "Empty", &dir.0.join("export.iconize")).is_err());
        let empty_file = dir.0.join("empty.iconize");
        fs::write(
            &empty_file,
            serde_json::to_vec(&pack_value(Vec::new())).unwrap(),
        )
        .unwrap();
        assert!(import_pack(&paths, &empty_file).is_err());
        assert!(read_pack_file(&paths, &empty_file).is_err());
        assert_eq!(packs(&paths).unwrap().len(), 1);
    }

    #[test]
    fn export_import_round_trip_with_taken_name() {
        let (dir, paths) = temp_paths("roundtrip");
        let icon = dir.0.join("icon.png");
        write_png(&icon);
        config_with_icon(&paths, &icon, 1.3);
        save_pack(&paths, "Night").unwrap();
        let exported = dir.0.join("night.iconize");
        export_pack(&paths, "Night", &exported).unwrap();
        let data: Value = serde_json::from_slice(&fs::read(&exported).unwrap()).unwrap();
        assert_eq!(
            data.get("format").and_then(Value::as_str),
            Some("iconize-pack")
        );
        assert_eq!(import_pack(&paths, &exported).unwrap(), "Night (2)");
        assert_eq!(packs(&paths).unwrap().len(), 2);
        delete_pack(&paths, "Night").unwrap();
        assert_eq!(packs(&paths).unwrap()[0].name, "Night (2)");
    }

    #[test]
    fn pack_limits_and_case_duplicates_are_rejected() {
        let (dir, paths) = temp_paths("validate");
        let image = Value::String(png_base64());
        let duplicates = pack_value(vec![
            pack_entry("Zen", Some(image.clone())),
            pack_entry("zen", Some(image.clone())),
        ]);
        assert!(validate_pack(&duplicates).is_err());
        let missing = pack_value(vec![pack_entry("zen", None)]);
        assert!(validate_pack(&missing)
            .unwrap_err()
            .to_string()
            .contains("image"));
        let non_string = pack_value(vec![pack_entry("zen", Some(Value::from(42)))]);
        assert!(validate_pack(&non_string)
            .unwrap_err()
            .to_string()
            .contains("image"));
        let too_many = pack_value(
            (0..=MAX_PACK_ENTRIES)
                .map(|index| pack_entry(&format!("app{index}"), Some(image.clone())))
                .collect(),
        );
        assert!(validate_pack(&too_many).is_err());
        let oversized = dir.0.join("big.iconize");
        fs::File::create(&oversized)
            .unwrap()
            .set_len(PACK_LIMIT_BYTES + 1)
            .unwrap();
        assert!(import_pack(&paths, &oversized).is_err());
    }

    #[test]
    fn favorites_add_and_remove() {
        let (dir, paths) = temp_paths("favorites");
        fs::write(data_file(&paths, "favorites"), "{broken").unwrap();
        assert!(favorites(&paths).is_err());
        assert_eq!(
            fs::read(data_file(&paths, "favorites")).unwrap(),
            b"{broken"
        );
        fs::remove_file(data_file(&paths, "favorites")).unwrap();
        assert!(favorites(&paths).unwrap().is_empty());
        let icon = dir.0.join("icon.png");
        write_png(&icon);
        let icon = icon.to_string_lossy().into_owned();
        add_favorite(&paths, &icon, "Icon", "https://example.test").unwrap();
        add_favorite(&paths, &icon, "Icon", "").unwrap();
        // The pinned copy must survive removal of the original file. The
        // same pinning path is used for icons downloaded from a URL.
        fs::remove_file(&icon).unwrap();
        let items = favorites(&paths).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].source, "https://example.test");
        assert!(Path::new(&items[0].path).exists());
        remove_favorite(&paths, &items[0].path).unwrap();
        assert!(favorites(&paths).unwrap().is_empty());
    }

    #[test]
    fn remove_unknown_favorite_is_error_and_keeps_file() {
        let (_dir, paths) = temp_paths("favorite-unknown");
        let file = data_file(&paths, "favorites");
        let original = br#"[{"path":"/tmp/icon.png","title":"Icon","source":"","author":""}]"#;
        fs::write(&file, original).unwrap();
        assert!(remove_favorite(&paths, "/tmp/missing.png").is_err());
        assert_eq!(fs::read(&file).unwrap(), original);
    }

    #[test]
    fn save_pack_uses_desktop_app_name() {
        let (dir, paths) = temp_paths("pack-name");
        let icon = dir.0.join("icon.png");
        write_png(&icon);
        let icon = icon.to_string_lossy().into_owned();
        let mut config = Config::default();
        // The fake zen.desktop in temp_paths has Name=Zen. The config key
        // differs in case, so this also covers case-insensitive matching.
        config.set_string("overrides", "ZEN", &icon);
        config.set_string("sources", "ZEN", &icon);
        save_config(&config, &paths).unwrap();
        save_pack(&paths, "Night").unwrap();
        let pack = stored_pack(&paths, "Night").unwrap();
        let entries = pack.get("entries").and_then(Value::as_array).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].get("app_id").and_then(Value::as_str),
            Some("ZEN")
        );
        assert_eq!(entries[0].get("name").and_then(Value::as_str), Some("Zen"));
    }

    #[test]
    fn add_favorite_invalid_url_keeps_favorites_file() {
        let (_dir, paths) = temp_paths("favorite-url");
        let favorites_file = data_file(&paths, "favorites");
        let original =
            b"[{\"path\":\"/tmp/icon.png\",\"title\":\"Icon\",\"source\":\"\",\"author\":\"\"}]";
        fs::write(&favorites_file, original).unwrap();
        // A space in the host is rejected by download_url validation before
        // any network access, so this test needs no network.
        let error = add_favorite(&paths, "https://exa mple.test/icon.png", "Icon", "").unwrap_err();
        assert!(error.to_string().contains("URL"), "{error}");
        assert_eq!(fs::read(&favorites_file).unwrap(), original);
    }

    #[test]
    fn apply_pack_tray_aliases_include_tray_variants() {
        let (_dir, paths) = temp_paths("tray-aliases");
        let mut entry = pack_entry("org.example.Zen", Some(Value::String(png_base64())));
        if let Some(map) = entry.as_object_mut() {
            map.insert("kind".to_owned(), Value::String("tray".to_owned()));
            map.insert("name".to_owned(), Value::String("Zen Browser".to_owned()));
        }
        let mut packs = Map::new();
        packs.insert("Night".to_owned(), pack_value(vec![entry]));
        write_packs(&paths, &packs).unwrap();
        with_history_suppressed(|| save_config(&Config::default(), &paths)).unwrap();
        assert_eq!(apply_pack(&paths, "Night", None).unwrap(), 1);
        let config = load_config(&paths).unwrap();
        let aliases: Vec<String> = config
            .value("tray")
            .and_then(Value::as_object)
            .and_then(|tray| tray.get("org.example.Zen"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(aliases.first().map(String::as_str), Some("org.example.Zen"));
        for expected in crate::tray::aliases("org.example.Zen", "Zen Browser") {
            assert!(
                aliases
                    .iter()
                    .any(|alias| alias.eq_ignore_ascii_case(&expected)),
                "missing alias {expected} in {aliases:?}"
            );
        }
        assert!(aliases.iter().any(|alias| alias == "zen"));
        assert!(aliases.iter().any(|alias| alias == "zen browser"));
    }

    #[test]
    fn remove_favorite_by_original_local_path() {
        let (dir, paths) = temp_paths("favorite-remove-original");
        let icon = dir.0.join("icon.png");
        write_png(&icon);
        let original = icon.to_string_lossy().into_owned();
        add_favorite(&paths, &original, "Icon", "").unwrap();
        let items = favorites(&paths).unwrap();
        assert_eq!(items.len(), 1);
        assert_ne!(items[0].path, original);
        assert!(items[0].path.contains("library-assets"));
        assert_eq!(items[0].source, "");
        // A non-canonical spelling of the original path resolves to the
        // same file and is recognized by content hash.
        let dotted = dir.0.join("./icon.png").to_string_lossy().into_owned();
        remove_favorite(&paths, &dotted).unwrap();
        assert!(favorites(&paths).unwrap().is_empty());
    }

    #[test]
    fn remove_favorite_by_pinned_path() {
        let (dir, paths) = temp_paths("favorite-remove-pinned");
        let icon = dir.0.join("icon.png");
        write_png(&icon);
        add_favorite(&paths, &icon.to_string_lossy(), "Icon", "").unwrap();
        let pinned = favorites(&paths).unwrap()[0].path.clone();
        remove_favorite(&paths, &pinned).unwrap();
        assert!(favorites(&paths).unwrap().is_empty());
    }

    #[test]
    fn repeated_add_favorite_does_not_duplicate() {
        let (dir, paths) = temp_paths("favorite-duplicate");
        let icon = dir.0.join("icon.png");
        write_png(&icon);
        let original = icon.to_string_lossy().into_owned();
        add_favorite(&paths, &original, "Icon", "https://example.test").unwrap();
        add_favorite(&paths, &original, "Other title", "").unwrap();
        let items = favorites(&paths).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Icon");
        assert_eq!(items[0].source, "https://example.test");
    }

    #[test]
    fn corrupt_data_files_are_reported_and_left_untouched() {
        let (_dir, paths) = temp_paths("corrupt");
        fs::write(data_file(&paths, "packs"), "{broken").unwrap();
        fs::write(data_file(&paths, "history"), "{broken").unwrap();
        assert!(packs(&paths).is_err());
        assert!(history(&paths).is_err());
        assert!(undo(&paths).is_err());
        assert_eq!(fs::read(data_file(&paths, "packs")).unwrap(), b"{broken");
        assert_eq!(fs::read(data_file(&paths, "history")).unwrap(), b"{broken");
    }

    #[test]
    fn pack_details_expose_entries_for_review_and_search() {
        let (_dir, paths) = temp_paths("pack-details");
        let mut dock_entry = pack_entry("zen", Some(Value::String(png_base64())));
        if let Some(map) = dock_entry.as_object_mut() {
            map.insert("name".to_owned(), Value::String("Zen".to_owned()));
            map.insert("scale".to_owned(), Value::from(1.3));
        }
        let mut tray_entry = pack_entry("org.example.Zen", Some(Value::String(png_base64())));
        if let Some(map) = tray_entry.as_object_mut() {
            map.insert("kind".to_owned(), Value::String("tray".to_owned()));
            map.insert("name".to_owned(), Value::String("Zen Tray".to_owned()));
            map.insert("scale".to_owned(), Value::from(1.25));
        }
        let mut stored = Map::new();
        stored.insert("Night".to_owned(), pack_value(vec![dock_entry, tray_entry]));
        write_packs(&paths, &stored).unwrap();

        // The stored name is found case-insensitively and reported as stored.
        let detail = stored_pack_detail(&paths, "night");
        assert_eq!(detail.name, "Night");
        assert_eq!(detail.entries.len(), 2);
        let dock = detail
            .entries
            .iter()
            .find(|entry| entry.kind == "dock")
            .unwrap();
        assert_eq!(dock.app_id, "zen");
        assert_eq!(dock.name, "Zen");
        assert_eq!(dock.scale, 1.3);
        assert!(dock.image_path.as_ref().unwrap().exists());
        let tray = detail
            .entries
            .iter()
            .find(|entry| entry.kind == "tray")
            .unwrap();
        assert_eq!(tray.app_id, "org.example.Zen");
        assert_eq!(tray.scale, 1.25);
        assert!(tray.image_path.as_ref().unwrap().exists());
        assert_eq!(
            detail
                .entries
                .iter()
                .filter(|entry| entry.app_id.eq_ignore_ascii_case("ZEN"))
                .count(),
            1
        );
        assert_eq!(
            detail
                .entries
                .iter()
                .filter(|entry| entry.app_id.eq_ignore_ascii_case("org.example.zen"))
                .count(),
            1
        );
        assert!(detail.matches_search("zen tray"));
        assert!(detail.matches_search("ORG.EXAMPLE.ZEN"));
        assert!(!detail.matches_search("firefox"));
        assert_eq!(pack_details(&paths).unwrap().len(), 1);
    }

    #[test]
    fn import_review_does_not_save_until_confirmed() {
        let (dir, paths) = temp_paths("import-review");
        let file = dir.0.join("night.iconize");
        fs::write(
            &file,
            pack_value(vec![pack_entry("zen", Some(Value::String(png_base64())))]).to_string(),
        )
        .unwrap();
        let detail = read_pack_file(&paths, &file).unwrap();
        assert_eq!(detail.name, "Night");
        assert_eq!(detail.entries.len(), 1);
        assert_eq!(detail.entries[0].app_id, "zen");
        assert!(detail.entries[0].image_path.as_ref().unwrap().exists());
        // Reviewing must not add the pack to the collection.
        assert!(packs(&paths).unwrap().is_empty());
        assert!(pack_details(&paths).unwrap().is_empty());
        assert_eq!(import_pack(&paths, &file).unwrap(), "Night");
        assert_eq!(packs(&paths).unwrap().len(), 1);
    }

    #[test]
    fn save_pack_selected_saves_only_checked_apps() {
        let (dir, paths) = temp_paths("pack-selected");
        let icon = dir.0.join("icon.png");
        write_png(&icon);
        let icon = icon.to_string_lossy().into_owned();
        let mut config = Config::default();
        for app_id in ["zen", "beta"] {
            config.set_string("overrides", app_id, &icon);
            config.set_string("sources", app_id, &icon);
        }
        config
            .section_mut("scales")
            .insert("zen".to_owned(), Value::from(1.3));
        config
            .section_mut("scales")
            .insert("beta".to_owned(), Value::from(0.9));
        save_config(&config, &paths).unwrap();

        // Case-insensitive selection; an app without an override is skipped
        // and does not count towards the saved entries.
        let saved = save_pack_selected(
            &paths,
            "Selected",
            &[PackSelection::dock("ZEN"), PackSelection::dock("missing")],
        )
        .unwrap();
        assert_eq!(saved, 1);
        let detail = stored_pack_detail(&paths, "Selected");
        assert_eq!(detail.entries.len(), 1);
        assert_eq!(detail.entries[0].kind, "dock");
        assert_eq!(detail.entries[0].app_id, "zen");
        assert_eq!(detail.entries[0].scale, 1.3);

        // Duplicate names are rejected case-insensitively, without
        // replacing the existing pack.
        assert!(save_pack_selected(&paths, "selected", &[PackSelection::dock("beta")]).is_err());
        assert_eq!(stored_pack_detail(&paths, "Selected").entries.len(), 1);
        // Empty selections and selections with no override save nothing.
        assert!(save_pack_selected(&paths, "Empty", &[]).is_err());
        assert!(save_pack_selected(&paths, "Empty", &[PackSelection::dock("missing")]).is_err());
        assert!(
            save_pack_selected(&paths, "Empty", &[PackSelection::new("panel", "zen")]).is_err()
        );
        assert_eq!(packs(&paths).unwrap().len(), 1);
    }

    #[test]
    fn history_details_and_restore_one_app() {
        let (dir, paths) = temp_paths("history-details");
        let icon = dir.0.join("icon.png");
        write_png(&icon);
        let previous = Config::default();
        with_history_suppressed(|| save_config(&previous, &paths)).unwrap();
        let mut current = Config::default();
        let icon_text = icon.to_string_lossy().into_owned();
        current.set_string("overrides", "zen", &icon_text);
        current.set_string("sources", "zen", &icon_text);
        current
            .section_mut("scales")
            .insert("zen".to_owned(), Value::from(1.3));
        save_config(&current, &paths).unwrap();

        let details = history_details(&paths).unwrap();
        assert_eq!(details.len(), 1);
        assert!(details[0].entry_for("dock", "zen").is_none());
        assert_eq!(details[0].subtitle_for("dock", "zen"), "Исходная иконка");
        let id = details[0].id.clone();
        // Restoring the original icon removes the override and records the
        // transition exactly once, so it can itself be undone.
        assert!(restore_history_app(&paths, &id, "dock", "ZEN").unwrap());
        assert!(load_config(&paths).unwrap().keys("overrides").is_empty());
        assert_eq!(history(&paths).unwrap().len(), 2);
    }

    #[test]
    fn history_details_report_icon_source_and_scale() {
        let (dir, paths) = temp_paths("history-restore-scale");
        let icon = dir.0.join("icon.png");
        write_png(&icon);
        let make_config = |scale: f64| {
            let mut config = Config::default();
            let icon_text = icon.to_string_lossy().into_owned();
            config.set_string("overrides", "zen", &icon_text);
            config.set_string("sources", "zen", &icon_text);
            config
                .section_mut("scales")
                .insert("zen".to_owned(), Value::from(scale));
            config
        };
        let previous = make_config(0.8);
        with_history_suppressed(|| save_config(&previous, &paths)).unwrap();
        save_config(&make_config(1.3), &paths).unwrap();

        let detail = history_details(&paths).unwrap().remove(0);
        let entry = detail.entry_for("dock", "ZEN").unwrap();
        assert_eq!(entry.app_id, "zen");
        assert!(entry.icon.is_some());
        assert!(entry.source.is_some());
        assert_eq!(entry.scale, 0.8);
        assert_eq!(detail.subtitle_for("dock", "zen"), "80 %");
        assert!(restore_history_app(&paths, &detail.id, "dock", "zen").unwrap());
        let scale = load_config(&paths)
            .unwrap()
            .value("scales")
            .and_then(Value::as_object)
            .and_then(|scales| scales.get("zen"))
            .and_then(Value::as_f64)
            .unwrap();
        assert_eq!(scale, 0.8);
    }

    #[test]
    fn favorites_detailed_includes_author() {
        let (dir, paths) = temp_paths("favorites-author");
        let icon = dir.0.join("icon.png");
        write_png(&icon);
        add_favorite_with_author(
            &paths,
            &icon.to_string_lossy(),
            "Icon",
            "https://example.test",
            "Ada",
        )
        .unwrap();
        let detailed = favorites_detailed(&paths).unwrap();
        assert_eq!(detailed.len(), 1);
        assert_eq!(detailed[0].author, "Ada");
        assert_eq!(detailed[0].source, "https://example.test");
        // The original Favorite shape keeps working unchanged.
        assert_eq!(favorites(&paths).unwrap()[0].title, "Icon");
        // Legacy entries without an author field read back with an empty one.
        fs::write(
            data_file(&paths, "favorites"),
            "[{\"path\":\"/tmp/icon.png\",\"title\":\"Legacy\",\"source\":\"\"}]",
        )
        .unwrap();
        let detailed = favorites_detailed(&paths).unwrap();
        assert_eq!(detailed.len(), 1);
        assert_eq!(detailed[0].author, "");
    }

    #[test]
    fn apply_pack_mapped_remaps_and_validates_before_writing() {
        let (_dir, paths) = temp_paths("pack-mapped");
        let mut tray_entry = pack_entry("old-tray", Some(Value::String(png_base64())));
        if let Some(map) = tray_entry.as_object_mut() {
            map.insert("kind".to_owned(), Value::String("tray".to_owned()));
            map.insert("name".to_owned(), Value::String("Old Tray".to_owned()));
        }
        let entries = vec![
            pack_entry("old-dock", Some(Value::String(png_base64()))),
            tray_entry,
            pack_entry("old-dock-two", Some(Value::String(png_base64()))),
        ];
        let mut packs = Map::new();
        packs.insert("Night".to_owned(), pack_value(entries));
        write_packs(&paths, &packs).unwrap();
        with_history_suppressed(|| save_config(&Config::default(), &paths)).unwrap();
        let before = fs::read(&paths.config).unwrap();

        let duplicate_entry = [
            PackAssignment::new(0, "zen".to_owned(), "Zen".to_owned()),
            PackAssignment::new(0, "zen".to_owned(), "Zen".to_owned()),
        ];
        assert!(apply_pack_mapped(&paths, "Night", &duplicate_entry).is_err());
        let duplicate_target = [
            PackAssignment::new(0, "zen".to_owned(), "Zen".to_owned()),
            PackAssignment::new(2, "ZEN".to_owned(), "Zen".to_owned()),
        ];
        assert!(apply_pack_mapped(&paths, "Night", &duplicate_target).is_err());
        let uninstalled = [PackAssignment::new(
            0,
            "missing-app".to_owned(),
            "Missing".to_owned(),
        )];
        assert!(apply_pack_mapped(&paths, "Night", &uninstalled).is_err());
        let bad_index = [PackAssignment::new(99, "zen".to_owned(), "Zen".to_owned())];
        assert!(apply_pack_mapped(&paths, "Night", &bad_index).is_err());
        assert_eq!(fs::read(&paths.config).unwrap(), before);
        assert!(history(&paths).unwrap().is_empty());

        let assignments = [
            PackAssignment::new(0, "ZEN".to_owned(), "Ignored".to_owned()),
            PackAssignment::new(1, "telegram".to_owned(), "Telegram".to_owned()),
        ];
        assert_eq!(apply_pack_mapped(&paths, "Night", &assignments).unwrap(), 2);
        let config = load_config(&paths).unwrap();
        assert!(config.get_string("overrides", "zen").is_some());
        assert!(fs::read_to_string(&paths.config)
            .unwrap()
            .contains("telegram"));
        assert_eq!(history(&paths).unwrap().len(), 1);
    }

    #[test]
    fn corrupt_json_details_are_reported_and_left_untouched() {
        let (dir, paths) = temp_paths("corrupt-details");
        fs::write(data_file(&paths, "packs"), "{broken").unwrap();
        fs::write(data_file(&paths, "history"), "{broken").unwrap();
        fs::write(data_file(&paths, "favorites"), "{broken").unwrap();
        assert!(pack_details(&paths).is_err());
        assert!(history_details(&paths).is_err());
        assert!(favorites_detailed(&paths).is_err());
        assert!(restore_history_app(&paths, "missing", "dock", "zen").is_err());
        let file = dir.0.join("broken.iconize");
        fs::write(&file, "{broken").unwrap();
        assert!(read_pack_file(&paths, &file).is_err());
        assert!(packs(&paths).is_err());
        assert_eq!(fs::read(data_file(&paths, "packs")).unwrap(), b"{broken");
        assert_eq!(fs::read(data_file(&paths, "history")).unwrap(), b"{broken");
        assert_eq!(
            fs::read(data_file(&paths, "favorites")).unwrap(),
            b"{broken"
        );
    }
}
