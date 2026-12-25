//! Low-level, bounded icon-history primitives.
//!
//! This module intentionally depends only on [`crate::config`] and `std`
//! (plus the JSON and hashing crates already used for the on-disk format),
//! never on `core` or `library`. That lets `core::save_config` record a
//! transition without an architectural cycle `core -> library -> core`,
//! while `library` keeps the public `HistoryEntry`/`Pack`/`Favorite`
//! types and the restore/undo policy on top of these primitives.
//!
//! On-disk layout, compatible with the previous `library.rs`
//! implementation and with the Python implementation before it. All files
//! live directly in the data directory passed to each function.
//!
//! - `history.json` is a JSON array of at most 40 `{time, state}` entries,
//!   oldest first. `time` is an ISO-8601 UTC timestamp string and `state`
//!   is a frozen state (see below).
//! - `history-current.json` is the marker `{key, state}` for the state
//!   currently saved on disk. `key` is the plain state extracted from the
//!   saved config and `state` is its frozen form.
//! - `library-assets/<sha256>.<ext>` holds pinned copies of icon files
//!   referenced by a frozen state, so later edits of the original files
//!   cannot change a saved state.
//!
//! A state contains only `overrides`, `sources`, `scales`, `trayIcons`
//! and `tray`. `palette` and any other configuration fields are never
//! part of a state, so palette-only saves create no history entry.
//!
//! Recording a transition is two-phase so a failed config save cannot
//! create phantom history. [`prepare_before`] only reads the marker and
//! pins the previous state's assets; it writes neither `history.json`
//! nor `history-current.json`. The caller then saves the config and only
//! on success calls [`commit_transition`], which appends the frozen
//! previous state and advances the marker to the new current state.
//! [`refresh_marker`] quietly re-points the marker for no-op and
//! palette-only saves without adding an entry.
//!
//! Every JSON write goes through [`crate::config::publish`] (atomic
//! rename, mode `0600`) with recursively sorted object keys, exactly as
//! `library.rs` wrote these files. A missing or corrupt `history.json`
//! or marker is treated as empty rather than an error, and never causes
//! a panic or touches the saved config.

use crate::config::{
    map_get_string, map_remove, map_section_mut, map_set_string, publish, BoxError, Config,
};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const HISTORY_LIMIT: usize = 40;
const STATE_KEYS: [&str; 5] = ["overrides", "sources", "scales", "trayIcons", "tray"];

fn data_file(data_dir: &Path, name: &str) -> PathBuf {
    data_dir.join(format!("{name}.json"))
}

/// Read a JSON data file. A missing or corrupt file yields `default`, so a
/// damaged history or marker file never takes the caller down. Other I/O
/// errors are still reported.
fn read_json(path: &Path, default: Value) -> Result<Value, BoxError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(default),
        Err(err) => return Err(Box::new(err)),
    };
    Ok(serde_json::from_slice(&bytes).unwrap_or(default))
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

fn pin_bytes(data_dir: &Path, bytes: &[u8], extension: &str) -> Result<String, BoxError> {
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
    let target = data_dir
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

/// Pin a local file into `library-assets`. URLs and bare theme names are
/// kept as they are; the restore path resolves them again later.
fn pin_value(data_dir: &Path, value: &str) -> Result<String, BoxError> {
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
    pin_bytes(data_dir, &bytes, extension)
}

/// Extract the history state from `config`.
///
/// Only `overrides`, `sources`, `scales`, `trayIcons` and `tray` are
/// kept; `palette` and unknown fields are excluded. A missing section
/// becomes an empty object, and a non-object section other than the
/// legacy `tray` value is replaced by an empty object, matching the
/// previous `library.rs` behaviour.
pub(crate) fn state_of(config: &Config) -> Value {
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

fn scope_mut(state: &mut Value, tray: bool) -> Option<&mut Map<String, Value>> {
    let root = state.as_object_mut()?;
    if tray {
        Some(map_section_mut(root, "trayIcons"))
    } else {
        Some(root)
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

/// Copy every referenced local icon into `library-assets` so later edits
/// of the original files cannot change a saved state. The dock scope and
/// the `trayIcons` scope are frozen independently. Entries whose source
/// and override are both empty are dropped from `overrides`/`sources`,
/// exactly as the previous `library.rs` froze states.
fn freeze_state(data_dir: &Path, state: &Value) -> Result<Value, BoxError> {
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
                    let pinned_source = pin_value(data_dir, &source)?;
                    let pinned_override = match &override_value {
                        Some(value) if !value.trim().is_empty() => {
                            Some(pin_value(data_dir, value)?)
                        }
                        _ => None,
                    };
                    if let Some(scope) = scope_mut(&mut frozen, tray) {
                        map_set_string(scope, "sources", &key, &pinned_source);
                        match pinned_override {
                            Some(value) => map_set_string(scope, "overrides", &key, &value),
                            None => map_remove(scope, "overrides", &key),
                        }
                    }
                }
                None => {
                    if let Some(scope) = scope_mut(&mut frozen, tray) {
                        map_remove(scope, "overrides", &key);
                        map_remove(scope, "sources", &key);
                    }
                }
            }
        }
    }
    Ok(frozen)
}

/// Read the raw history entries from `history.json`, oldest first.
///
/// Entries without an object `state` are dropped. A missing or corrupt
/// file, or a document that is not an array, yields an empty list. This
/// is the minimal read helper the future `library` undo/restore code
/// needs; it does not duplicate the public `HistoryEntry` type.
pub(crate) fn read_history(data_dir: &Path) -> Result<Vec<Value>, BoxError> {
    let value = read_json(&data_file(data_dir, "history"), Value::Array(Vec::new()))?;
    match value {
        Value::Array(items) => Ok(items
            .into_iter()
            .filter(|item| item.get("state").map(Value::is_object).unwrap_or(false))
            .collect()),
        _ => Ok(Vec::new()),
    }
}

/// Write raw history entries to `history.json`, keeping only the newest
/// 40. The write is atomic through [`crate::config::publish`] with
/// deterministically sorted keys.
pub(crate) fn write_history(data_dir: &Path, items: &[Value]) -> Result<(), BoxError> {
    let start = items.len().saturating_sub(HISTORY_LIMIT);
    write_json(
        &data_file(data_dir, "history"),
        &Value::Array(items[start..].to_vec()),
    )
}

fn read_marker(data_dir: &Path) -> Result<Option<Value>, BoxError> {
    let value = read_json(
        &data_file(data_dir, "history-current"),
        Value::Object(Map::new()),
    )?;
    Ok(if value.is_object() { Some(value) } else { None })
}

fn write_marker(data_dir: &Path, key: &Value, state: &Value) -> Result<(), BoxError> {
    let mut marker = Map::new();
    marker.insert("key".to_owned(), key.clone());
    marker.insert("state".to_owned(), state.clone());
    write_json(
        &data_file(data_dir, "history-current"),
        &Value::Object(marker),
    )
}

/// The frozen state stored in the marker, but only when the marker
/// describes exactly `state`. This is the fast path that avoids
/// re-pinning assets for the state that is already saved on disk.
fn marker_frozen_state(marker: Option<&Value>, state: &Value) -> Option<Value> {
    let marker = marker?;
    if marker.get("key") != Some(state) {
        return None;
    }
    marker
        .get("state")
        .filter(|frozen| frozen.is_object())
        .cloned()
}

fn now_iso() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default();
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    let (hour, minute, second) = (rest / 3600, (rest % 3600) / 60, rest % 60);
    // Civil-from-days conversion, after Howard Hinnant.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// A previous state prepared for a possible history entry.
///
/// Produced by [`prepare_before`] before the new config is saved and
/// consumed by [`commit_transition`] after the save succeeds. The fields
/// are private so callers cannot fabricate or mutate a prepared state.
#[derive(Clone, Debug)]
pub(crate) struct PreparedBefore {
    /// Plain state of the previous config, as extracted by [`state_of`].
    previous_state: Value,
    /// The same state with local icon files pinned into
    /// `library-assets`, ready to store in `history.json`.
    frozen_state: Value,
}

/// Prepare the previous state for a transition that may be recorded.
///
/// This only reads the marker and pins the previous state's assets into
/// `library-assets`. It writes neither `history.json` nor
/// `history-current.json`, so if the caller's subsequent config save
/// fails, no phantom history entry or marker advance is left behind;
/// at most some content-addressed asset copies remain, which are
/// harmless and reused by later freezes.
///
/// When the marker already describes `previous`, its frozen state is
/// reused instead of re-pinning. A corrupt marker is treated as absent.
pub(crate) fn prepare_before(
    data_dir: &Path,
    previous: &Config,
) -> Result<PreparedBefore, BoxError> {
    let previous_state = state_of(previous);
    let marker = read_marker(data_dir)?;
    let frozen_state = match marker_frozen_state(marker.as_ref(), &previous_state) {
        Some(frozen) => frozen,
        None => freeze_state(data_dir, &previous_state)?,
    };
    Ok(PreparedBefore {
        previous_state,
        frozen_state,
    })
}

/// Record a prepared transition after the new config was saved.
///
/// Call this only once saving `current` has succeeded. If the state did
/// not change (including palette-only changes, which [`state_of`]
/// excludes), nothing is added and `false` is returned; the caller may
/// still call [`refresh_marker`] for such saves. Otherwise the frozen
/// previous state is appended to `history.json` as a `{time, state}`
/// entry, the list is trimmed to the newest 40 entries, the marker is
/// advanced to `current`, and `true` is returned.
///
/// The current state is frozen before `history.json` is written, so a
/// pinning failure leaves both history files untouched.
pub(crate) fn commit_transition(
    data_dir: &Path,
    before: PreparedBefore,
    current: &Config,
) -> Result<bool, BoxError> {
    let current_state = state_of(current);
    if before.previous_state == current_state {
        return Ok(false);
    }
    let frozen_current = freeze_state(data_dir, &current_state)?;
    let mut items = read_history(data_dir)?;
    let mut entry = Map::new();
    entry.insert("time".to_owned(), Value::String(now_iso()));
    entry.insert("state".to_owned(), before.frozen_state);
    items.push(Value::Object(entry));
    write_history(data_dir, &items)?;
    write_marker(data_dir, &current_state, &frozen_current)?;
    Ok(true)
}

/// Quietly point the marker at `current` without adding a history entry.
///
/// Intended for no-op and palette-only saves, where the saved state did
/// not change but the marker may be missing or stale (for example after
/// the first save, or after `history-current.json` was damaged). If the
/// marker already describes `current`, nothing is written or pinned.
pub(crate) fn refresh_marker(data_dir: &Path, current: &Config) -> Result<(), BoxError> {
    let current_state = state_of(current);
    let marker = read_marker(data_dir)?;
    if marker_frozen_state(marker.as_ref(), &current_state).is_some() {
        return Ok(());
    }
    let frozen = freeze_state(data_dir, &current_state)?;
    write_marker(data_dir, &current_state, &frozen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            loop {
                let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!(
                    "iconize-history-test-{label}-{}-{counter}",
                    std::process::id()
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("failed to create temp dir: {error}"),
                }
            }
        }

        fn data_dir(&self) -> PathBuf {
            self.0.join("data")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn config_with_scale(scale: f64) -> Config {
        let mut config = Config::default();
        config
            .section_mut("scales")
            .insert("zen".to_owned(), Value::from(scale));
        config
    }

    fn config_with_icon(icon: &Path, scale: f64) -> Config {
        let mut config = config_with_scale(scale);
        let icon = icon.to_string_lossy().into_owned();
        config.set_string("overrides", "zen", &icon);
        config.set_string("sources", "zen", &icon);
        config
    }

    fn history_file(data_dir: &Path) -> PathBuf {
        data_dir.join("history.json")
    }

    fn marker_file(data_dir: &Path) -> PathBuf {
        data_dir.join("history-current.json")
    }

    fn marker(data_dir: &Path) -> Value {
        serde_json::from_slice(&fs::read(marker_file(data_dir)).unwrap()).unwrap()
    }

    #[test]
    fn state_of_excludes_palette_and_unknown_fields() {
        let mut config = config_with_scale(1.2);
        config.set_value("palette", serde_json::json!({"colors": ["#ffffff"]}));
        config.set_value("futureField", serde_json::json!({"enabled": true}));
        config.set_value(
            "trayIcons",
            serde_json::json!({"overrides": {"zen": "tray-icon"}}),
        );
        config.set_value("tray", serde_json::json!({"zen": ["zen"]}));

        let state = state_of(&config);
        let root = state.as_object().unwrap();
        let mut keys: Vec<&str> = root.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["overrides", "scales", "sources", "tray", "trayIcons"]
        );
        assert_eq!(state["scales"]["zen"], Value::from(1.2));
        assert_eq!(state["trayIcons"]["overrides"]["zen"], "tray-icon");
        assert_eq!(state["tray"]["zen"][0], "zen");
    }

    #[test]
    fn prepare_before_pins_assets_but_writes_no_history_or_marker() {
        let dir = TempDir::new("prepare");
        let data_dir = dir.data_dir();
        let icon = dir.0.join("icon.png");
        fs::write(&icon, b"fake-png-bytes").unwrap();
        let previous = config_with_icon(&icon, 1.0);

        let before = prepare_before(&data_dir, &previous).unwrap();

        assert!(!history_file(&data_dir).exists());
        assert!(!marker_file(&data_dir).exists());
        let pinned = before.frozen_state["overrides"]["zen"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_ne!(pinned, icon.to_string_lossy());
        let pinned_path = Path::new(&pinned);
        assert_eq!(
            pinned_path.parent().and_then(Path::file_name),
            Some(std::ffi::OsStr::new("library-assets"))
        );
        assert_eq!(fs::read(pinned_path).unwrap(), b"fake-png-bytes");
        assert_eq!(before.frozen_state["sources"]["zen"], pinned);
        assert_eq!(before.previous_state, state_of(&previous));
    }

    #[test]
    fn commit_after_change_adds_exactly_one_entry() {
        let dir = TempDir::new("commit");
        let data_dir = dir.data_dir();
        let previous = config_with_scale(1.0);
        let current = config_with_scale(1.5);

        let before = prepare_before(&data_dir, &previous).unwrap();
        assert!(commit_transition(&data_dir, before, &current).unwrap());

        let items = read_history(&data_dir).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["state"], state_of(&previous));
        let time = items[0]["time"].as_str().unwrap();
        assert_eq!(time.len(), 20, "unexpected timestamp {time}");
        assert!(time.ends_with('Z'), "unexpected timestamp {time}");
    }

    #[test]
    fn noop_and_palette_only_saves_add_no_entry() {
        let dir = TempDir::new("noop");
        let data_dir = dir.data_dir();
        let mut previous = config_with_scale(1.0);
        previous.set_value("palette", serde_json::json!({"colors": ["#ff0000"]}));
        let mut current = config_with_scale(1.0);
        current.set_value("palette", serde_json::json!({"colors": ["#0000ff"]}));
        current.set_value("futureField", serde_json::json!(true));

        // Identical config.
        let before = prepare_before(&data_dir, &previous).unwrap();
        assert!(!commit_transition(&data_dir, before, &previous).unwrap());
        // Palette-only (and unknown-field) change.
        let before = prepare_before(&data_dir, &previous).unwrap();
        assert!(!commit_transition(&data_dir, before, &current).unwrap());
        assert!(!history_file(&data_dir).exists());
        assert!(read_history(&data_dir).unwrap().is_empty());

        // Refreshing the marker for such a save still adds no entry.
        refresh_marker(&data_dir, &current).unwrap();
        assert!(!history_file(&data_dir).exists());
        let marker = marker(&data_dir);
        assert_eq!(marker["key"], state_of(&current));
        assert!(marker["key"].get("palette").is_none());
    }

    #[test]
    fn history_is_limited_to_forty_entries() {
        let dir = TempDir::new("limit");
        let data_dir = dir.data_dir();
        for step in 0..45 {
            let previous = config_with_scale(step as f64);
            let current = config_with_scale(step as f64 + 1.0);
            let before = prepare_before(&data_dir, &previous).unwrap();
            assert!(commit_transition(&data_dir, before, &current).unwrap());
        }

        let items = read_history(&data_dir).unwrap();
        assert_eq!(items.len(), HISTORY_LIMIT);
        // The five oldest transitions were trimmed; entries stay oldest first.
        assert_eq!(items[0]["state"]["scales"]["zen"].as_f64(), Some(5.0));
        assert_eq!(
            items[HISTORY_LIMIT - 1]["state"]["scales"]["zen"].as_f64(),
            Some(44.0)
        );
    }

    #[test]
    fn marker_after_commit_matches_current() {
        let dir = TempDir::new("marker");
        let data_dir = dir.data_dir();
        let icon = dir.0.join("icon.png");
        fs::write(&icon, b"current-icon").unwrap();
        let previous = config_with_scale(1.0);
        let current = config_with_icon(&icon, 1.0);

        let before = prepare_before(&data_dir, &previous).unwrap();
        assert!(commit_transition(&data_dir, before, &current).unwrap());

        let marker = marker(&data_dir);
        assert_eq!(marker["key"], state_of(&current));
        let pinned = marker["state"]["overrides"]["zen"].as_str().unwrap();
        assert_ne!(pinned, icon.to_string_lossy());
        assert_eq!(fs::read(pinned).unwrap(), b"current-icon");
    }

    #[test]
    fn corrupt_history_and_marker_are_handled_without_panic() {
        let dir = TempDir::new("corrupt");
        let data_dir = dir.data_dir();
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(history_file(&data_dir), "{broken").unwrap();
        fs::write(marker_file(&data_dir), "not json").unwrap();
        let config_sentinel = data_dir.join("config.json");
        fs::write(&config_sentinel, "{\"overrides\":{}}").unwrap();

        assert!(read_history(&data_dir).unwrap().is_empty());
        let previous = config_with_scale(1.0);
        let current = config_with_scale(2.0);
        let before = prepare_before(&data_dir, &previous).unwrap();
        assert!(commit_transition(&data_dir, before, &current).unwrap());

        let items = read_history(&data_dir).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["state"], state_of(&previous));
        assert_eq!(marker(&data_dir)["key"], state_of(&current));
        // The saved config next to the damaged files is never touched.
        assert_eq!(
            fs::read_to_string(&config_sentinel).unwrap(),
            "{\"overrides\":{}}"
        );

        // A history document that is valid JSON but not an array, and a
        // marker that is not an object, are likewise treated as empty.
        fs::write(history_file(&data_dir), "{\"state\":{}}").unwrap();
        fs::write(marker_file(&data_dir), "[]").unwrap();
        assert!(read_history(&data_dir).unwrap().is_empty());
        refresh_marker(&data_dir, &current).unwrap();
        assert_eq!(marker(&data_dir)["key"], state_of(&current));
    }
}
