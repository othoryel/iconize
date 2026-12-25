use serde_json::{Map, Value};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

const CORRUPT: &str = "Повреждён файл настроек Iconize";
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Atomically publish `content` at `path` with permission bits `mode`.
///
/// The content is written to a new temporary file in the destination
/// directory and renamed over `path`, so readers only ever see a complete
/// file. If `path` already contains exactly `content`, it is not rewritten
/// (its inode and modification time stay unchanged), although its
/// permission bits are still corrected to `mode`. Returns whether the file
/// was replaced.
pub fn publish(path: &Path, content: &[u8], mode: u32) -> io::Result<bool> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }

    match fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => {
            if fs::read(path)? == content {
                if metadata.permissions().mode() & 0o7777 != mode & 0o7777 {
                    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
                }
                return Ok(false);
            }
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let (tmp, mut file) = loop {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        let tmp = directory.join(format!(
            ".iconize-{}-{counter}-{nanos}.tmp",
            std::process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)
        {
            Ok(file) => break (tmp, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };

    let result = (|| -> io::Result<()> {
        file.write_all(content)?;
        file.flush()?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map(|()| true)
}

/// Return the object stored under `section`, creating or repairing it first.
///
/// A missing section becomes an empty object; a non-object value is replaced
/// by an empty object, matching the guarantee callers need before writing
/// into a section.
pub fn map_section_mut<'a>(
    map: &'a mut Map<String, Value>,
    section: &str,
) -> &'a mut Map<String, Value> {
    let value = map
        .entry(section.to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if !value.is_object() {
        *value = Value::Object(Map::new());
    }
    value
        .as_object_mut()
        .expect("section was just ensured to be an object")
}

/// Look up a string in `map[section][key]`.
///
/// An exact key wins; otherwise the first case-insensitive key match is
/// used, mirroring Python's `config_value`. Non-string values yield `None`.
pub fn map_get_string(map: &Map<String, Value>, section: &str, key: &str) -> Option<String> {
    let section = map.get(section)?.as_object()?;
    if let Some(value) = section.get(key) {
        return value.as_str().map(str::to_owned);
    }
    let wanted = key.to_lowercase();
    section
        .iter()
        .find(|(name, _)| name.to_lowercase() == wanted)
        .and_then(|(_, value)| value.as_str().map(str::to_owned))
}

/// Store a string in `map[section][key]`, creating the section if needed.
pub fn map_set_string(map: &mut Map<String, Value>, section: &str, key: &str, value: &str) {
    map_section_mut(map, section).insert(key.to_owned(), Value::String(value.to_owned()));
}

/// Remove the exact `key` from `map[section]` if the section is an object.
pub fn map_remove(map: &mut Map<String, Value>, section: &str, key: &str) {
    if let Some(section) = map.get_mut(section).and_then(Value::as_object_mut) {
        section.remove(key);
    }
}

/// Keys of a legacy `tray` value, following Python's truthiness and
/// iteration rules in `load_config`. `None` means no migration happens.
fn legacy_tray_keys(value: &Value) -> Result<Option<Vec<String>>, BoxError> {
    match value {
        Value::Null => Ok(None),
        Value::Bool(false) => Ok(None),
        Value::Bool(true) => Err("'bool' object is not iterable".into()),
        Value::Number(number) if number.as_f64() == Some(0.0) => Ok(None),
        Value::Number(_) => Err("number object is not iterable".into()),
        Value::String(text) if text.is_empty() => Ok(None),
        Value::String(text) => Ok(Some(text.chars().map(|ch| ch.to_string()).collect())),
        Value::Array(items) if items.is_empty() => Ok(None),
        Value::Array(items) => {
            let mut keys = Vec::new();
            for item in items {
                match item {
                    Value::String(key) => keys.push(key.clone()),
                    Value::Array(_) | Value::Object(_) => {
                        return Err("unhashable type in legacy tray".into());
                    }
                    _ => {}
                }
            }
            Ok(Some(keys))
        }
        Value::Object(map) if map.is_empty() => Ok(None),
        Value::Object(map) => Ok(Some(map.keys().cloned().collect())),
    }
}

/// The Iconize JSON configuration.
///
/// The whole document is kept as a JSON object so fields this module does
/// not know about (`palette`, `tray`, `library`, and anything added later)
/// survive a load/save round trip unchanged.
#[derive(Clone, Debug)]
pub struct Config {
    root: Map<String, Value>,
}

impl Default for Config {
    fn default() -> Self {
        let mut root = Map::new();
        for section in ["overrides", "scales", "sources"] {
            root.insert(section.to_owned(), Value::Object(Map::new()));
        }
        Self { root }
    }
}

impl Config {
    /// Load the configuration from `path`, compatible with Python's
    /// `load_config`.
    ///
    /// A missing file yields empty `overrides`/`scales`/`sources`. Invalid
    /// JSON, a non-object document, or a non-object `overrides`, `scales`
    /// or `sources` section is an error and the file is left untouched.
    /// Missing `scales`/`sources` default to empty objects, while a missing
    /// `overrides` is an error, exactly as in Python. A truthy legacy
    /// `tray` mapping is migrated into `trayIcons` when `trayIcons` is
    /// absent; the `tray` field itself is preserved.
    pub fn load_from(path: &Path) -> Result<Self, BoxError> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(Box::new(error)),
        };
        let mut root = match serde_json::from_slice::<Value>(&bytes)? {
            Value::Object(map) => map,
            _ => return Err(CORRUPT.into()),
        };
        if !matches!(root.get("overrides"), Some(Value::Object(_))) {
            return Err(CORRUPT.into());
        }
        for section in ["scales", "sources"] {
            let value = root
                .entry(section.to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            if !value.is_object() {
                return Err(CORRUPT.into());
            }
        }

        let migration_keys = if root.contains_key("trayIcons") {
            None
        } else {
            match root.get("tray") {
                Some(tray) => legacy_tray_keys(tray)?,
                None => None,
            }
        };
        if let Some(keys) = migration_keys {
            let mut tray_icons = Map::new();
            for section in ["overrides", "sources", "scales"] {
                let mut migrated = Map::new();
                if let Some(Value::Object(values)) = root.get(section) {
                    for key in &keys {
                        if let Some(value) = values.get(key) {
                            migrated.insert(key.clone(), value.clone());
                        }
                    }
                }
                tray_icons.insert(section.to_owned(), Value::Object(migrated));
            }
            root.insert("trayIcons".to_owned(), Value::Object(tray_icons));
        }

        Ok(Self { root })
    }

    /// Save as pretty JSON with a trailing newline and mode `0600`,
    /// published atomically through [`publish`].
    pub fn save_to(&self, path: &Path) -> Result<(), BoxError> {
        let mut text = serde_json::to_string_pretty(&self.root)?;
        text.push('\n');
        publish(path, text.as_bytes(), 0o600)?;
        Ok(())
    }

    pub fn root(&self) -> &Map<String, Value> {
        &self.root
    }

    pub fn root_mut(&mut self) -> &mut Map<String, Value> {
        &mut self.root
    }

    pub fn section(&self, section: &str) -> Option<&Map<String, Value>> {
        self.root.get(section).and_then(Value::as_object)
    }

    pub fn section_mut(&mut self, section: &str) -> &mut Map<String, Value> {
        map_section_mut(&mut self.root, section)
    }

    /// Exact key first, then case-insensitive; see [`map_get_string`].
    pub fn get_string(&self, section: &str, key: &str) -> Option<String> {
        map_get_string(&self.root, section, key)
    }

    pub fn set_string(&mut self, section: &str, key: &str, value: &str) {
        map_set_string(&mut self.root, section, key, value);
    }

    pub fn remove(&mut self, section: &str, key: &str) {
        map_remove(&mut self.root, section, key);
    }

    pub fn keys(&self, section: &str) -> Vec<String> {
        self.section(section)
            .map(|section| section.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub fn value(&self, name: &str) -> Option<&Value> {
        self.root.get(name)
    }

    pub fn set_value(&mut self, name: &str, value: Value) {
        self.root.insert(name.to_owned(), value);
    }

    /// The `trayIcons` settings, guaranteeing that `overrides`, `sources`
    /// and `scales` inside it are objects. Other fields are preserved.
    pub fn tray_settings_mut(&mut self) -> &mut Map<String, Value> {
        let settings = map_section_mut(&mut self.root, "trayIcons");
        for section in ["overrides", "sources", "scales"] {
            map_section_mut(settings, section);
        }
        settings
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            loop {
                let counter = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!(
                    "iconize-config-test-{label}-{}-{counter}",
                    std::process::id()
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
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

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn preserves_unknown_fields() {
        let dir = TempDir::new("unknown");
        let path = dir.join("config.json");
        let initial = serde_json::json!({
            "overrides": {"zen": "old"},
            "scales": {},
            "sources": {},
            "palette": {"custom": "keep", "colors": ["#ffffff"]},
            "tray": {"zen": ["zen"]},
            "library": {"favorites": [1, true, null]},
            "future": {"nested": {"value": 1.5}}
        });
        fs::write(&path, serde_json::to_string_pretty(&initial).unwrap()).unwrap();

        let mut config = Config::load_from(&path).unwrap();
        config.set_string("overrides", "zen", "new");
        config.save_to(&path).unwrap();

        let bytes = fs::read(&path).unwrap();
        assert!(bytes.ends_with(b"\n"));
        assert_eq!(mode(&path), 0o600);
        let saved: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(saved["overrides"]["zen"], "new");
        for field in ["palette", "tray", "library", "future"] {
            assert_eq!(saved[field], initial[field], "field {field} was changed");
        }
    }

    #[test]
    fn migrates_legacy_tray() {
        let dir = TempDir::new("migration");
        let path = dir.join("config.json");
        let initial = serde_json::json!({
            "overrides": {"zen": "zen-icon", "other": "other-icon", "extra": "extra-icon"},
            "sources": {"zen": "zen-source"},
            "scales": {"other": 0.8, "extra": 1.4},
            "tray": {"zen": ["zen"], "other": ["other"], "missing": ["missing"]}
        });
        fs::write(&path, serde_json::to_string_pretty(&initial).unwrap()).unwrap();

        let config = Config::load_from(&path).unwrap();
        let expected = serde_json::json!({
            "overrides": {"zen": "zen-icon", "other": "other-icon"},
            "sources": {"zen": "zen-source"},
            "scales": {"other": 0.8}
        });
        assert_eq!(config.value("trayIcons"), Some(&expected));
        assert_eq!(config.value("tray"), Some(&initial["tray"]));

        // An existing trayIcons section is never overwritten by migration.
        let mut with_tray_icons = initial.clone();
        with_tray_icons["trayIcons"] = serde_json::json!({"overrides": {"kept": "kept-icon"}});
        fs::write(
            &path,
            serde_json::to_string_pretty(&with_tray_icons).unwrap(),
        )
        .unwrap();
        let config = Config::load_from(&path).unwrap();
        assert_eq!(
            config.value("trayIcons"),
            Some(&with_tray_icons["trayIcons"])
        );
    }

    #[test]
    fn corrupted_config_is_not_overwritten() {
        let dir = TempDir::new("corrupted");
        let path = dir.join("config.json");
        for content in [
            "{",
            "[]",
            "{\"scales\": {}, \"sources\": {}}",
            "{\"overrides\": []}",
            "{\"overrides\": {}, \"scales\": null}",
            "{\"overrides\": {}, \"sources\": \"bad\"}",
        ] {
            fs::write(&path, content).unwrap();
            assert!(Config::load_from(&path).is_err(), "accepted {content}");
            assert_eq!(fs::read_to_string(&path).unwrap(), content);
        }
    }

    #[test]
    fn publish_skips_identical_content_and_sets_mode() {
        let dir = TempDir::new("publish");
        let path = dir.join("nested/file.txt");
        assert!(publish(&path, b"same", 0o640).unwrap());
        assert_eq!(mode(&path), 0o640);
        let before = fs::metadata(&path).unwrap();

        assert!(!publish(&path, b"same", 0o600).unwrap());
        let after = fs::metadata(&path).unwrap();
        assert_eq!(after.ino(), before.ino());
        assert_eq!(after.mtime(), before.mtime());
        assert_eq!(after.mtime_nsec(), before.mtime_nsec());
        assert_eq!(fs::read(&path).unwrap(), b"same");
        assert_eq!(mode(&path), 0o600);

        assert!(publish(&path, b"changed", 0o644).unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"changed");
        assert_eq!(mode(&path), 0o644);
    }

    #[test]
    fn get_string_is_case_insensitive_with_exact_match_first() {
        let mut config = Config::default();
        config.set_string("overrides", "Zen", "variant");
        assert_eq!(
            config.get_string("overrides", "zen").as_deref(),
            Some("variant")
        );
        assert_eq!(
            config.get_string("overrides", "ZEN").as_deref(),
            Some("variant")
        );
        config.set_string("overrides", "zen", "exact");
        assert_eq!(
            config.get_string("overrides", "zen").as_deref(),
            Some("exact")
        );
        assert_eq!(config.get_string("missing", "zen"), None);
        assert_eq!(
            map_get_string(config.root(), "overrides", "zEn").as_deref(),
            Some("variant")
        );
    }

    #[test]
    fn missing_file_defaults_and_tray_settings_are_repaired() {
        let dir = TempDir::new("missing");
        let path = dir.join("absent/config.json");
        let mut config = Config::load_from(&path).unwrap();
        for section in ["overrides", "scales", "sources"] {
            assert!(config.section(section).unwrap().is_empty());
            assert!(config.keys(section).is_empty());
        }

        config.set_value(
            "trayIcons",
            serde_json::json!({"overrides": "bad", "custom": 1}),
        );
        let settings = config.tray_settings_mut();
        for section in ["overrides", "sources", "scales"] {
            assert!(settings[section].is_object(), "{section} is not an object");
        }
        assert_eq!(settings["custom"], 1);
    }

    #[test]
    fn existing_tray_icons_wins_over_legacy_tray_without_merging() {
        let dir = TempDir::new("tray-icons-wins");
        let path = dir.join("config.json");
        let initial = serde_json::json!({
            "overrides": {"zen": "legacy-zen", "other": "legacy-other"},
            "sources": {"zen": "legacy-source"},
            "scales": {"zen": 1.25},
            "tray": {"zen": ["zen"], "other": ["other"]},
            "trayIcons": {
                "overrides": {"kept": "kept-icon"},
                "custom": {"preserve": true}
            }
        });
        let original = serde_json::to_string_pretty(&initial).unwrap();
        fs::write(&path, &original).unwrap();

        let config = Config::load_from(&path).unwrap();
        assert_eq!(config.value("trayIcons"), Some(&initial["trayIcons"]));
        assert_eq!(config.value("tray"), Some(&initial["tray"]));
        assert_eq!(fs::read_to_string(&path).unwrap(), original);

        config.save_to(&path).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["trayIcons"], initial["trayIcons"]);
        assert_eq!(saved["tray"], initial["tray"]);
    }

    #[test]
    fn save_to_writes_private_json_and_preserves_palette_and_future_fields() {
        let dir = TempDir::new("save-private");
        let path = dir.join("config.json");
        fs::write(&path, "old contents").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        let mut config = Config::default();
        config.set_string("overrides", "zen", "zen-icon");
        let palette = serde_json::json!({
            "custom": "keep",
            "colors": ["#ffffff", "#000000"]
        });
        let future = serde_json::json!({
            "enabled": true,
            "nested": {"threshold": 1.5, "labels": ["new", null]}
        });
        config.set_value("palette", palette.clone());
        config.set_value("futureField", future.clone());
        config.save_to(&path).unwrap();

        let bytes = fs::read(&path).unwrap();
        assert_eq!(mode(&path), 0o600);
        assert!(bytes.ends_with(b"}\n"));
        assert!(!bytes.ends_with(b"\n\n"));
        let saved: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(saved["palette"], palette);
        assert_eq!(saved["futureField"], future);

        let reloaded = Config::load_from(&path).unwrap();
        assert_eq!(
            reloaded.get_string("overrides", "zen").as_deref(),
            Some("zen-icon")
        );
        assert_eq!(reloaded.value("palette"), Some(&palette));
        assert_eq!(reloaded.value("futureField"), Some(&future));
    }

    #[test]
    fn damaged_sections_are_rejected_without_rewriting_the_file() {
        let dir = TempDir::new("damaged-sections");
        let path = dir.join("config.json");
        let damaged_values = [
            Value::Null,
            Value::Bool(true),
            serde_json::json!(1),
            serde_json::json!("bad"),
            serde_json::json!([]),
        ];

        for section in ["overrides", "scales", "sources"] {
            for damaged in &damaged_values {
                let mut initial = serde_json::json!({
                    "overrides": {},
                    "scales": {},
                    "sources": {}
                });
                initial[section] = damaged.clone();
                // Distinctive formatting makes an accidental rewrite visible
                // even if the parsed JSON would compare equal.
                let original = format!("{}  ", serde_json::to_string(&initial).unwrap());
                fs::write(&path, &original).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
                let before = fs::metadata(&path).unwrap();

                assert!(
                    Config::load_from(&path).is_err(),
                    "accepted damaged {section}: {damaged}"
                );

                let after = fs::metadata(&path).unwrap();
                assert_eq!(fs::read_to_string(&path).unwrap(), original);
                assert_eq!(after.ino(), before.ino());
                assert_eq!(after.mtime(), before.mtime());
                assert_eq!(after.mtime_nsec(), before.mtime_nsec());
                assert_eq!(mode(&path), 0o640);
            }
        }

        let original = "{\"scales\": {}, \"sources\": {}}  ";
        fs::write(&path, original).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let before = fs::metadata(&path).unwrap();
        assert!(Config::load_from(&path).is_err());
        let after = fs::metadata(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(after.ino(), before.ino());
        assert_eq!(after.mtime(), before.mtime());
        assert_eq!(after.mtime_nsec(), before.mtime_nsec());
        assert_eq!(mode(&path), 0o640);
    }

    #[test]
    fn missing_optional_sections_default_without_rewriting_the_file() {
        let dir = TempDir::new("missing-optional-sections");
        let path = dir.join("config.json");
        let original = "{\"overrides\": {\"zen\": \"zen-icon\"}}  ";
        fs::write(&path, original).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let before = fs::metadata(&path).unwrap();

        let config = Config::load_from(&path).unwrap();
        assert_eq!(
            config.get_string("overrides", "zen").as_deref(),
            Some("zen-icon")
        );
        for section in ["scales", "sources"] {
            assert!(config.section(section).unwrap().is_empty());
        }

        let after = fs::metadata(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(after.ino(), before.ino());
        assert_eq!(after.mtime(), before.mtime());
        assert_eq!(after.mtime_nsec(), before.mtime_nsec());
        assert_eq!(mode(&path), 0o640);
    }
}
