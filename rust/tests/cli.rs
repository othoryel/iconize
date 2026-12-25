//! Black-box CLI tests: run the real binary in a fully isolated HOME/XDG
//! sandbox so the developer's real config is never touched. std only.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        let path = std::env::temp_dir().join(format!(
            "iconize-cli-test-{name}-{}-{}-{stamp}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).expect("create temp dir");
        TempDir { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct TestEnv {
    home: PathBuf,
    config_home: PathBuf,
    data_home: PathBuf,
    cache_home: PathBuf,
    runtime_dir: PathBuf,
    data_dirs: PathBuf,
    config_dirs: PathBuf,
    state_home: PathBuf,
    ryoku_base: PathBuf,
    search_dir: PathBuf,
    _tmp: TempDir,
}

impl TestEnv {
    fn new(name: &str) -> Self {
        let tmp = TempDir::new(name);
        let root = tmp.path.clone();
        let env = TestEnv {
            home: root.join("home"),
            config_home: root.join("config"),
            data_home: root.join("data"),
            cache_home: root.join("cache"),
            runtime_dir: root.join("runtime"),
            data_dirs: root.join("data-dirs"),
            config_dirs: root.join("config-dirs"),
            state_home: root.join("state"),
            ryoku_base: root.join("ryoku-base"),
            search_dir: root.join("system-applications"),
            _tmp: tmp,
        };
        for dir in [
            &env.home,
            &env.config_home,
            &env.data_home,
            &env.cache_home,
            &env.runtime_dir,
            &env.data_dirs,
            &env.config_dirs,
            &env.state_home,
            &env.ryoku_base,
            &env.search_dir,
        ] {
            fs::create_dir_all(dir).expect("create sandbox dir");
        }
        env
    }

    fn config_path(&self) -> PathBuf {
        self.config_home.join("iconize").join("config.json")
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_iconize"))
            .args(args)
            .env_clear()
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.config_home)
            .env("XDG_DATA_HOME", &self.data_home)
            .env("XDG_CACHE_HOME", &self.cache_home)
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env(
                "XDG_DATA_DIRS",
                format!("{}:/usr/local/share:/usr/share", self.data_dirs.display()),
            )
            .env("XDG_CONFIG_DIRS", &self.config_dirs)
            .env("XDG_STATE_HOME", &self.state_home)
            .env("ICONIZE_RYOKU_BASE", &self.ryoku_base)
            .env("ICONIZE_NO_SYSTEMD", "1")
            .env("APP_ICON_SWITCHER_SEARCH_DIRS", &self.search_dir)
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .output()
            .expect("run iconize binary")
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn assert_exit(output: &Output, expected: i32) {
    assert_eq!(
        output.status.code(),
        Some(expected),
        "stdout:\n{}\nstderr:\n{}",
        stdout(output),
        stderr(output)
    );
}

fn write_file(path: &Path, contents: impl AsRef<[u8]>) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(path, contents).expect("write file");
}

// ---------------------------------------------------------------------------
// Minimal JSON parser (std only) for config.json and `doctor --json`.
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number(f64),
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(entries) => entries
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(text) => Some(text),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Number(number) => Some(*number),
            _ => None,
        }
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn parse(text: &'a str) -> Json {
        let mut parser = Parser {
            bytes: text.as_bytes(),
            pos: 0,
        };
        let value = parser.value();
        parser.ws();
        assert_eq!(
            parser.pos,
            parser.bytes.len(),
            "trailing data after JSON: {text}"
        );
        value
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) {
        self.ws();
        assert_eq!(
            self.peek(),
            Some(byte),
            "expected {:?} in JSON",
            byte as char
        );
        self.pos += 1;
    }

    fn literal(&mut self, literal: &str) {
        assert!(
            self.bytes[self.pos..].starts_with(literal.as_bytes()),
            "expected {literal} in JSON"
        );
        self.pos += literal.len();
    }

    fn value(&mut self) -> Json {
        self.ws();
        match self.peek().expect("unexpected end of JSON") {
            b'{' => {
                self.pos += 1;
                let mut entries = Vec::new();
                self.ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Json::Object(entries);
                }
                loop {
                    self.ws();
                    let key = self.string();
                    self.expect(b':');
                    let value = self.value();
                    entries.push((key, value));
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Json::Object(entries);
                        }
                        other => panic!("expected , or }} in JSON object, got {other:?}"),
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                self.ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Json::Array(items);
                }
                loop {
                    items.push(self.value());
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Json::Array(items);
                        }
                        other => panic!("expected , or ] in JSON array, got {other:?}"),
                    }
                }
            }
            b'"' => Json::Str(self.string()),
            b't' => {
                self.literal("true");
                Json::Bool(true)
            }
            b'f' => {
                self.literal("false");
                Json::Bool(false)
            }
            b'n' => {
                self.literal("null");
                Json::Null
            }
            _ => self.number(),
        }
    }

    fn number(&mut self) -> Json {
        let start = self.pos;
        while matches!(
            self.peek(),
            Some(b'-' | b'+' | b'0'..=b'9' | b'.' | b'e' | b'E')
        ) {
            self.pos += 1;
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).expect("number is utf8");
        Json::Number(
            text.parse()
                .unwrap_or_else(|_| panic!("bad JSON number: {text}")),
        )
    }

    fn hex4(&mut self) -> u32 {
        let text =
            std::str::from_utf8(&self.bytes[self.pos..self.pos + 4]).expect("\\u escape is utf8");
        self.pos += 4;
        u32::from_str_radix(text, 16).expect("bad \\u escape in JSON string")
    }

    fn string(&mut self) -> String {
        assert_eq!(self.peek(), Some(b'"'), "expected JSON string");
        self.pos += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let byte = self.peek().expect("unterminated JSON string");
            self.pos += 1;
            match byte {
                b'"' => break,
                b'\\' => {
                    let escape = self.peek().expect("unterminated JSON escape");
                    self.pos += 1;
                    match escape {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let code = self.hex4();
                            let ch = char::from_u32(code).unwrap_or('\u{FFFD}');
                            let mut buffer = [0_u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buffer).as_bytes());
                        }
                        other => panic!("bad JSON escape: {:?}", other as char),
                    }
                }
                _ => out.push(byte),
            }
        }
        String::from_utf8(out).expect("JSON string is utf8")
    }
}

fn parse_json(text: &str) -> Json {
    Parser::parse(text.trim())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn help_lists_commands() {
    let env = TestEnv::new("help");
    let output = env.run(&["--help"]);
    assert_exit(&output, 0);
    let out = stdout(&output);
    for command in ["list", "set", "doctor", "tray", "packs", "favorites"] {
        assert!(
            out.contains(&format!("  {command}")),
            "--help missing {command}:\n{out}"
        );
    }
}

#[test]
fn version_starts_with_iconize_1_0_0() {
    let env = TestEnv::new("version");
    let output = env.run(&["--version"]);
    assert_exit(&output, 0);
    let out = stdout(&output);
    assert!(
        out.starts_with("Iconize 1.1.0"),
        "unexpected --version output: {out:?}"
    );
}

#[test]
fn unknown_command_and_bare_set_are_usage_errors() {
    let env = TestEnv::new("usage");
    for args in [&["definitely-not-a-command"][..], &["set"][..]] {
        let output = env.run(args);
        assert_exit(&output, 2);
        let err = stderr(&output);
        assert!(
            err.contains("Usage: iconize"),
            "usage missing from stderr for {args:?}:\n{err}"
        );
    }
}

#[test]
fn invalid_scale_is_usage_error_and_leaves_config_alone() {
    let env = TestEnv::new("scale");
    for scale in ["NaN", "abc"] {
        let output = env.run(&["set", "zen", "firefox", "--scale", scale]);
        assert_exit(&output, 2);
        assert!(
            !env.config_path().exists(),
            "config must not be created for --scale {scale}"
        );
    }
    // An existing config must stay byte-for-byte identical too.
    let sentinel = b"{\"overrides\": {}}\n";
    write_file(&env.config_path(), sentinel);
    for scale in ["NaN", "abc"] {
        let output = env.run(&["set", "zen", "firefox", "--scale", scale]);
        assert_exit(&output, 2);
        assert_eq!(
            fs::read(env.config_path()).expect("read config"),
            sentinel,
            "config changed for --scale {scale}"
        );
    }
}

#[test]
fn fake_app_list_set_and_reset() {
    let env = TestEnv::new("fake-app");
    write_file(
        &env.search_dir.join("zen.desktop"),
        "[Desktop Entry]\nType=Application\nName=Zen\nIcon=zen\nExec=zen\n",
    );
    // Plant a theme icon named firefox inside the isolated HOME so that
    // `set zen firefox --scale 1.5` renders deterministically without
    // depending on a system Firefox installation.
    write_file(
        &env.home
            .join(".local/share/icons/hicolor/scalable/apps/firefox.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"64\" height=\"64\" viewBox=\"0 0 64 64\"><rect width=\"64\" height=\"64\" fill=\"#e66000\"/></svg>\n",
    );

    let output = env.run(&["list"]);
    assert_exit(&output, 0);
    let out = stdout(&output);
    assert!(
        out.lines().any(|line| line.starts_with("zen\tZen\t")),
        "list must show zen / Zen:\n{out}"
    );

    let output = env.run(&["set", "zen", "firefox", "--scale", "1.5"]);
    assert_exit(&output, 0);
    let out = stdout(&output);
    let prepared = out
        .trim()
        .strip_prefix("set zen -> ")
        .unwrap_or_else(|| panic!("unexpected set stdout: {out:?}"))
        .to_owned();
    assert!(!prepared.is_empty(), "set printed an empty icon path");

    let config_text = fs::read_to_string(env.config_path()).expect("read config.json");
    let config = parse_json(&config_text);
    assert_eq!(
        config
            .get("overrides")
            .and_then(|overrides| overrides.get("zen"))
            .and_then(Json::as_str),
        Some(prepared.as_str()),
        "overrides.zen mismatch in config:\n{config_text}"
    );
    assert_eq!(
        config
            .get("scales")
            .and_then(|scales| scales.get("zen"))
            .and_then(Json::as_f64),
        Some(1.5),
        "scales.zen must be 1.5 in config:\n{config_text}"
    );

    let managed = env.data_home.join("applications").join("zen.desktop");
    let managed_text = fs::read_to_string(&managed)
        .unwrap_or_else(|error| panic!("managed .desktop missing at {managed:?}: {error}"));
    assert!(
        managed_text.starts_with("# Managed by Iconize:"),
        "managed .desktop lacks marker:\n{managed_text}"
    );
    assert!(
        managed_text.contains(&format!("Icon={prepared}")),
        "managed .desktop must point at the prepared icon:\n{managed_text}"
    );

    let output = env.run(&["reset", "zen"]);
    assert_exit(&output, 0);
    let config_text = fs::read_to_string(env.config_path()).expect("read config.json");
    let config = parse_json(&config_text);
    assert_eq!(
        config
            .get("overrides")
            .and_then(|overrides| overrides.get("zen")),
        None,
        "reset must remove overrides.zen:\n{config_text}"
    );
    assert!(
        !managed.exists(),
        "managed .desktop must be removed by reset"
    );
}

#[test]
fn corrupt_config_is_reported_and_left_untouched() {
    let env = TestEnv::new("corrupt");
    let broken: &[u8] = b"{ this is not json !!\n";
    write_file(&env.config_path(), broken);
    for args in [&["list"][..], &["set", "zen", "firefox"][..]] {
        let output = env.run(args);
        assert_exit(&output, 1);
        assert_eq!(
            fs::read(env.config_path()).expect("read config"),
            broken,
            "corrupt config must stay byte-for-byte identical after {args:?}"
        );
    }
}

#[test]
fn sync_on_empty_environment_succeeds() {
    let env = TestEnv::new("sync");
    let output = env.run(&["sync"]);
    assert_exit(&output, 0);
    let out = stdout(&output);
    assert!(out.contains("sync done"), "unexpected sync stdout: {out:?}");
}

#[test]
fn doctor_json_has_expected_keys() {
    let env = TestEnv::new("doctor");
    let output = env.run(&["doctor", "--json"]);
    assert!(
        matches!(output.status.code(), Some(0) | Some(1)),
        "doctor --json exit must be 0 or 1, got {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        stdout(&output),
        stderr(&output)
    );
    let out = stdout(&output);
    let report = parse_json(&out);
    for key in ["backend", "supported", "connected", "palette", "tray_items"] {
        assert!(
            report.get(key).is_some(),
            "doctor --json missing key {key}:\n{out}"
        );
    }
    assert!(
        matches!(report.get("backend"), Some(Json::Null) | Some(Json::Str(_))),
        "backend must be a string or null:\n{out}"
    );
    assert!(
        matches!(report.get("supported"), Some(Json::Bool(_))),
        "supported must be a bool:\n{out}"
    );
    assert!(
        matches!(report.get("connected"), Some(Json::Bool(_))),
        "connected must be a bool:\n{out}"
    );
    assert!(
        matches!(report.get("palette"), Some(Json::Object(_))),
        "palette must be an object:\n{out}"
    );
    assert!(
        matches!(report.get("tray_items"), Some(Json::Array(_))),
        "tray_items must be an array:\n{out}"
    );
}

// A valid 1x1 transparent PNG, embedded so the tests stay std-only.
const MINIMAL_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

fn plant_fake_zen(env: &TestEnv) {
    write_file(
        &env.search_dir.join("zen.desktop"),
        "[Desktop Entry]\nType=Application\nName=Zen\nIcon=zen\nExec=zen\n",
    );
    // Plant a theme icon named firefox inside the isolated HOME so that
    // `set zen firefox` renders deterministically without depending on a
    // system Firefox installation.
    write_file(
        &env.home
            .join(".local/share/icons/hicolor/scalable/apps/firefox.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"64\" height=\"64\" viewBox=\"0 0 64 64\"><rect width=\"64\" height=\"64\" fill=\"#e66000\"/></svg>\n",
    );
}

#[test]
fn packs_save_list_export_delete_and_import_round_trip() {
    let env = TestEnv::new("packs");
    plant_fake_zen(&env);

    let output = env.run(&["set", "zen", "firefox"]);
    assert_exit(&output, 0);
    assert!(
        stdout(&output).starts_with("set zen -> "),
        "unexpected set stdout: {:?}",
        stdout(&output)
    );

    let output = env.run(&["packs", "save", "Night"]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), "saved pack Night\n");

    let output = env.run(&["packs", "list"]);
    assert_exit(&output, 0);
    assert_eq!(
        stdout(&output),
        "Night\t1\n",
        "packs list must show the pack name and its entry count"
    );

    let exported = env._tmp.path.join("night.iconize");
    let exported_arg = exported.to_string_lossy().into_owned();
    let output = env.run(&["packs", "export", "Night", &exported_arg]);
    assert_exit(&output, 0);
    assert_eq!(
        stdout(&output),
        format!("exported pack Night -> {exported_arg}\n")
    );
    let exported_text =
        fs::read_to_string(&exported).expect("exported pack file must exist in the temp dir");
    assert!(
        exported_text.trim_start().starts_with('{'),
        "exported pack must start with JSON:\n{exported_text}"
    );
    assert!(
        exported_text.contains("iconize-pack"),
        "exported pack must contain the iconize-pack format marker:\n{exported_text}"
    );
    let pack = parse_json(&exported_text);
    assert_eq!(
        pack.get("format").and_then(Json::as_str),
        Some("iconize-pack"),
        "exported pack format mismatch:\n{exported_text}"
    );
    assert_eq!(
        pack.get("name").and_then(Json::as_str),
        Some("Night"),
        "exported pack name mismatch:\n{exported_text}"
    );
    match pack.get("entries") {
        Some(Json::Array(entries)) => assert_eq!(
            entries.len(),
            1,
            "exported pack must contain one entry:\n{exported_text}"
        ),
        other => panic!("exported pack entries must be an array, got {other:?}:\n{exported_text}"),
    }

    let output = env.run(&["packs", "delete", "Night"]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), "deleted pack Night\n");

    let output = env.run(&["packs", "list"]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), "", "packs list must be empty after delete");

    let output = env.run(&["packs", "import", &exported_arg]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), "imported pack Night\n");

    // Importing the same file again must not overwrite the first pack:
    // the copy is stored under a unique suffixed name.
    let output = env.run(&["packs", "import", &exported_arg]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), "imported pack Night (2)\n");

    let output = env.run(&["packs", "list"]);
    assert_exit(&output, 0);
    assert_eq!(
        stdout(&output),
        "Night\t1\nNight (2)\t1\n",
        "both the original and the suffixed pack must be listed"
    );
}

#[test]
fn favorites_add_list_dedupe_and_remove() {
    let env = TestEnv::new("favorites");
    let icon = env._tmp.path.join("favorite.png");
    write_file(&icon, MINIMAL_PNG);
    let icon_arg = icon.to_string_lossy().into_owned();

    let output = env.run(&["favorites", "add", &icon_arg, "Favorite Icon"]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), format!("added favorite {icon_arg}\n"));

    let output = env.run(&["favorites", "list"]);
    assert_exit(&output, 0);
    let listed = stdout(&output);
    let lines: Vec<&str> = listed.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "favorites list must show one entry:\n{listed}"
    );
    let fields: Vec<&str> = lines[0].split('\t').collect();
    assert_eq!(
        fields.len(),
        3,
        "favorites list line must be path, title and source:\n{listed}"
    );
    // The stored path is the pinned copy under library-assets, not the
    // original file, and it is the path `favorites remove` expects.
    let pinned_path = fields[0].to_owned();
    assert!(
        !pinned_path.is_empty(),
        "favorites list path must not be empty"
    );
    assert!(
        Path::new(&pinned_path).exists(),
        "pinned favorite file must exist: {pinned_path}"
    );
    assert_eq!(
        fields[1], "Favorite Icon",
        "favorites list title mismatch:\n{listed}"
    );
    assert_eq!(
        fields[2], "",
        "favorites list source must be empty:\n{listed}"
    );

    // Adding the same icon again must not duplicate the entry.
    let output = env.run(&["favorites", "add", &icon_arg, "Favorite Icon"]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), format!("added favorite {icon_arg}\n"));

    let output = env.run(&["favorites", "list"]);
    assert_exit(&output, 0);
    assert_eq!(
        stdout(&output),
        format!("{pinned_path}\tFavorite Icon\t\n"),
        "re-adding a favorite must keep exactly the original entry"
    );

    let output = env.run(&["favorites", "remove", &pinned_path]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), format!("removed favorite {pinned_path}\n"));

    let output = env.run(&["favorites", "list"]);
    assert_exit(&output, 0);
    assert_eq!(
        stdout(&output),
        "",
        "favorites list must be empty after remove"
    );
}

#[test]
fn history_and_undo_on_empty_environment() {
    let env = TestEnv::new("history");

    let output = env.run(&["history"]);
    assert_exit(&output, 0);
    assert_eq!(
        stdout(&output),
        "",
        "history on an empty environment must print nothing"
    );

    let output = env.run(&["undo"]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), "nothing to undo\n");
}

#[test]
fn invalid_packs_and_favorites_usage_and_missing_pack_apply() {
    let env = TestEnv::new("packs-invalid");
    for args in [
        &["packs", "bogus"][..],
        &["favorites", "add"][..],
        &["packs", "export", "Night"][..],
    ] {
        let output = env.run(args);
        assert_exit(&output, 2);
        let err = stderr(&output);
        assert!(
            err.contains("Usage: iconize"),
            "usage missing from stderr for {args:?}:\n{err}"
        );
    }
    assert!(
        !env.config_path().exists(),
        "usage errors must not create a config"
    );

    // Applying a pack that does not exist is an operational error and
    // must leave the existing config byte-for-byte identical.
    let sentinel: &[u8] = b"{\"overrides\": {}}\n";
    write_file(&env.config_path(), sentinel);
    let output = env.run(&["packs", "apply", "Missing"]);
    assert_exit(&output, 1);
    let err = stderr(&output);
    assert!(
        err.contains("error:") && err.contains("Missing"),
        "applying a missing pack must report the pack name:\n{err}"
    );
    assert_eq!(
        fs::read(env.config_path()).expect("read config"),
        sentinel,
        "config must be unchanged after applying a missing pack"
    );
}

#[test]
fn palette_help_lists_palette_commands() {
    let env = TestEnv::new("palette-help");
    let output = env.run(&["--help"]);
    assert_exit(&output, 0);
    let out = stdout(&output);
    for command in [
        "palette status",
        "palette enable TARGET",
        "palette disable TARGET",
        "palette install",
        "palette heal",
    ] {
        assert!(
            out.contains(&format!("  {command}")),
            "--help missing {command}:\n{out}"
        );
    }
}

#[test]
fn palette_status_defaults_in_isolated_environment() {
    let env = TestEnv::new("palette-status");
    for args in [&["palette"][..], &["palette", "status"][..]] {
        let output = env.run(args);
        assert_exit(&output, 0);
        let out = stdout(&output);
        let colors = out.lines().next().unwrap_or_default();
        assert!(
            colors.starts_with("colors\t")
                && colors.contains("#000000")
                && colors.contains("#FFFFFF"),
            "palette status must show default colors for {args:?}:\n{out}"
        );
        for target in ["dock", "tray", "panel"] {
            assert!(
                out.lines().any(|line| {
                    line.starts_with(&format!("{target}\t"))
                        && line.contains("enabled: no")
                        && line.contains("available: no")
                }),
                "palette status {target} line mismatch for {args:?}:\n{out}"
            );
        }
    }
}

#[test]
fn invalid_palette_forms_are_usage_errors_and_leave_config_alone() {
    let env = TestEnv::new("palette-invalid");
    let sentinel: &[u8] = b"{\"overrides\": {}}\n";
    write_file(&env.config_path(), sentinel);
    for args in [
        &["palette", "bogus"][..],
        &["palette", "enable", "discrete"][..],
        &["palette", "enable"][..],
        &["palette", "disable", "dock", "extra"][..],
        &["palette", "install", "extra"][..],
    ] {
        let output = env.run(args);
        assert_exit(&output, 2);
        let err = stderr(&output);
        assert!(
            err.contains("Usage: iconize"),
            "usage missing from stderr for {args:?}:\n{err}"
        );
        assert_eq!(
            fs::read(env.config_path()).expect("read config"),
            sentinel,
            "config changed for {args:?}"
        );
    }
}

#[test]
fn palette_status_with_corrupt_config_fails_and_leaves_file_alone() {
    let env = TestEnv::new("palette-corrupt");
    let broken: &[u8] = b"{ this is not json !!\n";
    write_file(&env.config_path(), broken);
    let output = env.run(&["palette", "status"]);
    assert_exit(&output, 1);
    assert_eq!(
        fs::read(env.config_path()).expect("read config"),
        broken,
        "corrupt config must stay byte-for-byte identical"
    );
}

#[test]
fn palette_disable_install_and_heal_are_noops_without_ryoku() {
    let env = TestEnv::new("palette-apply");
    // No Ryoku surfaces exist in the isolated environment, so disabling a
    // target and installing/healing the integration change nothing and
    // succeed without systemd or D-Bus.
    let output = env.run(&["palette", "disable", "dock"]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), "palette dock disabled (unchanged)\n");
    let config_text = fs::read_to_string(env.config_path()).expect("read config.json");
    let config = parse_json(&config_text);
    assert_eq!(
        config
            .get("palette")
            .and_then(|palette| palette.get("dock")),
        Some(&Json::Bool(false)),
        "palette.dock must be saved as false:\n{config_text}"
    );

    for (args, expected) in [
        (&["palette", "install"][..], "palette install: unchanged\n"),
        (&["palette", "heal"][..], "palette heal: unchanged\n"),
    ] {
        let output = env.run(args);
        assert_exit(&output, 0);
        assert_eq!(stdout(&output), expected);
    }
}

#[test]
fn history_restore_and_trayless_library_changes_succeed() {
    let env = TestEnv::new("history-restore");
    plant_fake_zen(&env);

    let output = env.run(&["--help"]);
    assert_exit(&output, 0);
    assert!(
        stdout(&output).contains("history [restore ID]"),
        "help must document history restore: {:?}",
        stdout(&output)
    );

    let output = env.run(&["set", "zen", "firefox"]);
    assert_exit(&output, 0);
    let output = env.run(&["packs", "save", "Night"]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), "saved pack Night\n");

    // There is no supported tray in the isolated environment. That must not
    // turn otherwise successful library changes into failures.
    let output = env.run(&["reset-all"]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), "all custom icons removed\n");
    let output = env.run(&["packs", "apply", "Night"]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), "applied pack Night (1 override(s))\n");
    let output = env.run(&["undo"]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), "undone last change\n");

    let output = env.run(&["history"]);
    assert_exit(&output, 0);
    let history = stdout(&output);
    let id = history
        .lines()
        .next()
        .unwrap_or_default()
        .split('\t')
        .next()
        .unwrap_or_default()
        .to_owned();
    assert!(!id.is_empty(), "history must contain an entry: {history:?}");

    let output = env.run(&["history", "restore", id.as_str()]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), format!("restored history {id}\n"));

    let output = env.run(&["history", "restore", "missing"]);
    assert_exit(&output, 1);
    assert!(
        stderr(&output).contains("error:"),
        "missing history entry must be an operational error: {:?}",
        stderr(&output)
    );

    for args in [
        &["history", "bogus"][..],
        &["history", "restore"][..],
        &["history", "restore", id.as_str(), "extra"][..],
    ] {
        let output = env.run(args);
        assert_exit(&output, 2);
        assert!(
            stderr(&output).contains("Usage: iconize"),
            "usage missing from stderr for {args:?}: {:?}",
            stderr(&output)
        );
    }
}

#[test]
fn palette_unavailable_target_is_not_reported_as_success() {
    let env = TestEnv::new("palette-unavailable");

    let output = env.run(&["palette", "enable", "dock"]);
    assert_exit(&output, 1);
    assert!(
        stderr(&output).contains("unavailable"),
        "enabling an unavailable palette target must fail: {:?}",
        stderr(&output)
    );
    assert!(
        !env.config_path().exists(),
        "rejected palette enable must not create or change the config"
    );

    let sentinel: &[u8] =
        b"{\"overrides\":{},\"scales\":{},\"sources\":{},\"palette\":{\"dock\":true}}\n";
    write_file(&env.config_path(), sentinel);
    let output = env.run(&["palette", "install"]);
    assert_exit(&output, 1);
    assert!(
        stderr(&output).contains("unavailable"),
        "installing an enabled unavailable palette target must fail: {:?}",
        stderr(&output)
    );
    assert_eq!(
        fs::read(env.config_path()).expect("read config"),
        sentinel,
        "failed palette install must leave the config unchanged"
    );

    // Heal is the tolerant repair path: missing surfaces are skipped.
    let output = env.run(&["palette", "heal"]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), "palette heal: unchanged\n");
}

#[test]
fn empty_pack_and_unknown_favorite_are_errors() {
    let env = TestEnv::new("empty-pack-favorite");

    let output = env.run(&["packs", "save", "Empty"]);
    assert_exit(&output, 1);
    assert!(
        stderr(&output).contains("пустой"),
        "saving an empty pack must fail: {:?}",
        stderr(&output)
    );
    let output = env.run(&["packs", "list"]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), "", "empty pack must not be stored");

    let output = env.run(&["favorites", "remove", "/tmp/iconize-missing-favorite.png"]);
    assert_exit(&output, 1);
    assert!(
        stderr(&output).contains("Избранное не найдено"),
        "removing an unknown favorite must fail: {:?}",
        stderr(&output)
    );
    let output = env.run(&["favorites", "list"]);
    assert_exit(&output, 0);
    assert_eq!(stdout(&output), "", "favorites must stay empty");
}

#[test]
fn corrupt_library_files_are_errors_and_left_untouched() {
    let env = TestEnv::new("corrupt-library");
    for (file, args) in [
        ("packs.json", &["packs", "list"][..]),
        ("history.json", &["history"][..]),
        ("favorites.json", &["favorites", "list"][..]),
    ] {
        let path = env.data_home.join("iconize").join(file);
        write_file(&path, b"{broken");
        let output = env.run(args);
        assert_exit(&output, 1);
        assert!(
            stderr(&output).contains("Повреждён"),
            "corrupt {file} must be reported: {:?}",
            stderr(&output)
        );
        assert_eq!(
            fs::read(&path).expect("read corrupt library file"),
            b"{broken".to_vec(),
            "corrupt {file} must be left byte-for-byte identical"
        );
    }
}

#[test]
fn doctor_json_with_corrupt_config_still_emits_json() {
    let env = TestEnv::new("doctor-corrupt");
    let broken: &[u8] = b"{ this is not json !!\n";
    write_file(&env.config_path(), broken);

    let output = env.run(&["doctor", "--json"]);
    assert_exit(&output, 1);
    let report = parse_json(&stdout(&output));
    match report.get("error") {
        Some(Json::Str(error)) => assert!(!error.is_empty(), "doctor error must not be empty"),
        other => panic!("doctor --json error must be a string, got {other:?}"),
    }
    assert!(
        matches!(report.get("palette"), Some(Json::Object(entries)) if entries.is_empty()),
        "doctor --json palette must be an empty object for a corrupt config"
    );
    assert!(
        matches!(report.get("tray_items"), Some(Json::Array(items)) if items.is_empty()),
        "doctor --json tray_items must be an empty array for a corrupt config"
    );
    assert_eq!(
        fs::read(env.config_path()).expect("read config"),
        broken,
        "corrupt config must stay byte-for-byte identical"
    );
}
