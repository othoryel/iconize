//! Tray integration ported from `iconize/tray.py`.
//!
//! Ryoku: a managed overlay is generated from the pristine
//! `shell/services/Tray.qml` into `ryoku/user_edits`, composed atomically
//! with the palette overlay files (including the binary shader), and healed
//! by a systemd user path unit that
//! also watches `%t/ryoku-shell.sock`. A manual overlay without the
//! Iconize marker is never overwritten. The generated QML keeps the raw
//! host frame, so resetting an override (or losing the config) reapplies
//! the original icons, and `disconnectHost` clears the raw frame so a
//! later config reload cannot resurrect disconnected items with a
//! custom icon.
//!
//! Outside Ryoku the live items come from the standard
//! `org.kde.StatusNotifierWatcher` over D-Bus (via `busctl`, no shell,
//! with timeouts). Bare theme icon names are `replaceable` through the
//! user hicolor theme; absolute-path and pixmap-only items are
//! `preview-only`. Broken files and a missing D-Bus never panic.

use crate::config::{publish, BoxError, Config};
use crate::core::{load_config, Paths};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const BEGIN: &str = "    // Iconize tray begin";
pub const END: &str = "    // Iconize tray end";
const HOOK: &str = "root.iconizeApply(";
const DISCONNECT_SNIPPET: &str = " root.iconizeRawItems = []; root.iconizeHasFrame = false;";
const RENDERED_ASSIGNMENT: &str =
    "root.items = root.iconizeApply(frame && Array.isArray(frame.items) ? frame.items : []);";
const ORIGINAL_ASSIGNMENT: &str =
    "root.items = frame && Array.isArray(frame.items) ? frame.items : [];";
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayStatus {
    pub backend: Option<String>,
    pub desktop: String,
    pub supported: bool,
    pub connected: bool,
    pub overlay: String,
    pub overlay_installed: bool,
    pub stale: bool,
    pub conflict: bool,
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayItem {
    pub app_id: String,
    pub name: String,
    pub icon: String,
    pub capability: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveApp {
    pub app_id: String,
    pub name: String,
    pub icon: String,
    pub capability: String,
}

const BLOCK_BODY: &str = r##"    property var iconizeConfig: ({})
    property var iconizeRawItems: []
    property bool iconizeHasFrame: false
    FileView {
        id: iconizeFile
        path: (Quickshell.env('XDG_CONFIG_HOME') || Quickshell.env('HOME') + '/.config') + '/iconize/config.json'
        watchChanges: true
        printErrors: false
        onFileChanged: reload()
        onLoaded: {
            try { root.iconizeConfig = JSON.parse(text()); }
            catch (e) { console.warn('Iconize: invalid configuration'); return; }
            if (root.iconizeHasFrame)
                root.items = root.iconizeApply(root.iconizeRawItems);
        }
        onLoadFailed: {
            root.iconizeConfig = {};
            if (root.iconizeHasFrame)
                root.items = root.iconizeApply(root.iconizeRawItems);
        }
    }

    // A file missing at login may not be watched until the first load.
    Timer {
        interval: 2000
        repeat: true
        running: !iconizeFile.loaded
        onTriggered: iconizeFile.reload()
    }

    function iconizeLookup(item) {
        if (!item) return '';
        const cfg = root.iconizeConfig || {};
        const aliases = cfg.tray || {};
        const overrides = cfg.trayIcons ? cfg.trayIcons.overrides || {} : {};
        const ids = Object.keys(overrides).concat(
            Object.keys(aliases).filter(k =>
                !Object.prototype.hasOwnProperty.call(overrides, k)));
        const candidates = [item.id, item.title,
            item.tooltipTitle || (item.tooltip && item.tooltip.title)];
        for (const candidate of candidates) {
            const key = String(candidate || '').trim().split('\n')[0].trim().toLowerCase();
            if (!key) continue;
            const id = ids.find(k => k.toLowerCase() === key) ||
                       ids.find(k => Array.isArray(aliases[k]) &&
                           aliases[k].some(name => String(name).toLowerCase() === key));
            const icon = id && overrides[id];
            if (typeof icon !== 'string' || !icon) continue;
            let path = icon;
            if (path.startsWith('file://')) {
                try { path = decodeURIComponent(path.slice(7)); } catch (e) {}
            }
            if (path.startsWith('/'))
                return path.split('/').map(encodeURIComponent).join('/');
            return icon;
        }
        return '';
    }

    function iconizeSource(item) {
        // Proxies already carry the replacement. Native items have no service.
        if (!item || item.service) return '';
        const replacement = root.iconizeLookup(item);
        if (!replacement) return '';
        return replacement.startsWith('/') ? 'file://' + replacement
                                           : Quickshell.iconPath(replacement, true);
    }

    function iconizeApply(items) {
        // Keep the untouched host frame: a config reset reapplies it and
        // the original iconPath/iconName come back instead of the custom
        // icon sticking. Copies are mapped, raw items are never mutated.
        root.iconizeHasFrame = true;
        root.iconizeRawItems = Array.isArray(items) ? items.slice() : [];
        return root.iconizeRawItems.map(function(item) {
            const replacement = root.iconizeLookup(item);
            if (!replacement) return item;
            const copy = Object.assign({}, item);
            if (replacement.startsWith('/')) {
                copy.iconPath = replacement;
                copy.iconName = '';
            } else {
                delete copy.iconPath;
                copy.iconName = replacement;
            }
            return copy;
        });
    }
"##;

fn managed_block(include_disconnect: bool) -> String {
    let mut block = String::new();
    block.push_str(BEGIN);
    block.push('\n');
    block.push_str(BLOCK_BODY);
    if include_disconnect {
        block.push_str("    function disconnectHost() {");
        block.push_str(DISCONNECT_SNIPPET);
        block.push_str(" root.items = []; }\n");
    }
    block.push_str(END);
    block.push('\n');
    block
}

fn strip_managed(text: &str) -> Result<String, BoxError> {
    let begins = text.matches(BEGIN).count();
    let ends = text.matches(END).count();
    if begins == 0 && ends == 0 {
        return Ok(text.replace(DISCONNECT_SNIPPET, ""));
    }
    if begins != 1 || ends != 1 {
        return Err("Повреждена интеграция Iconize в Tray.qml".into());
    }
    let begin_at = text.find(BEGIN).unwrap_or(0);
    let line_start = text[..begin_at].rfind('\n').map(|at| at + 1).unwrap_or(0);
    let end_at = text.find(END).unwrap_or(text.len());
    let line_end = text[end_at..]
        .find('\n')
        .map(|at| end_at + at + 1)
        .unwrap_or(text.len());
    if line_end <= line_start {
        return Err("Повреждена интеграция Iconize в Tray.qml".into());
    }
    let mut prefix = &text[..line_start];
    // Rendering inserts one blank line before the block; drop it again
    // so render(render(x)) == render(x).
    if prefix.ends_with("\n\n") {
        prefix = &prefix[..prefix.len() - 1];
    }
    let mut stripped = String::with_capacity(text.len());
    stripped.push_str(prefix);
    stripped.push_str(&text[line_end..]);
    let stripped = stripped.replace(DISCONNECT_SNIPPET, "");
    Ok(stripped.replace(RENDERED_ASSIGNMENT, ORIGINAL_ASSIGNMENT))
}

fn frame_assignments(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    for (start, _) in text.match_indices("root.items") {
        let mut at = start + "root.items".len();
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        if at >= bytes.len() || bytes[at] != b'=' {
            continue;
        }
        if at + 1 < bytes.len() && bytes[at + 1] == b'=' {
            continue;
        }
        at += 1;
        if !text.is_char_boundary(at) {
            continue;
        }
        let Some(semi) = text[at..].find(';') else {
            continue;
        };
        let expr: String = text[at..at + semi]
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();
        if expr == "frame&&Array.isArray(frame.items)?frame.items:[]" {
            found.push((start, at + semi + 1));
        }
    }
    found
}

fn line_end_after_trim(text: &str, wanted: &str) -> Option<usize> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        offset += line.len();
        if line.trim() == wanted {
            return Some(offset);
        }
    }
    None
}

fn insert_import(text: String) -> Result<String, BoxError> {
    if text.contains("import Quickshell.Io") {
        return Ok(text);
    }
    if let Some(at) = line_end_after_trim(&text, "import Quickshell") {
        let mut out = text;
        out.insert_str(at, "import Quickshell.Io\n");
        return Ok(out);
    }
    let mut offset = 0;
    let mut last_import_end = None;
    for line in text.split_inclusive('\n') {
        offset += line.len();
        if line.trim_start().starts_with("import ") {
            last_import_end = Some(offset);
        }
    }
    match last_import_end {
        Some(at) => {
            let mut out = text;
            out.insert_str(at, "import Quickshell.Io\n");
            Ok(out)
        }
        None => Err("Версия Tray.qml не поддерживается".into()),
    }
}

/// Insert (or refresh) the Iconize hook in a pristine shared Tray.qml.
/// An already managed file is regenerated, which also upgrades overlays
/// written by older versions without the disconnect fix.
pub fn render_ryoku_tray(text: &str) -> Result<String, BoxError> {
    let mut text = strip_managed(text)?;
    let assignments = frame_assignments(&text);
    if assignments.len() != 1 {
        return Err("Версия Tray.qml не поддерживается".into());
    }
    let (start, end) = assignments[0];
    text.replace_range(start..end, RENDERED_ASSIGNMENT);
    let mut text = insert_import(text)?;
    let include_disconnect = !text.contains("function disconnectHost");
    if !include_disconnect && !text.contains(DISCONNECT_SNIPPET) {
        // Clearing the raw frame on disconnect is what stops a later
        // config reload from resurrecting items the host dropped.
        let at = text
            .find("function disconnectHost")
            .and_then(|start| text[start..].find('{').map(|brace| start + brace + 1))
            .ok_or_else(|| -> BoxError {
                "Версия Tray.qml не поддерживается".into()
            })?;
        text.insert_str(at, DISCONNECT_SNIPPET);
    }
    let anchor = line_end_after_trim(&text, "id: root")
        .or_else(|| line_end_after_trim(&text, "Singleton {"))
        .ok_or_else(|| -> BoxError {
            "Версия Tray.qml не поддерживается".into()
        })?;
    let insertion = format!("\n{}", managed_block(include_disconnect));
    text.insert_str(anchor, &insertion);
    if !text.contains(HOOK) {
        return Err("Повреждена интеграция Iconize в Tray.qml".into());
    }
    Ok(text)
}

#[derive(Clone, Debug)]
struct Layout {
    config_home: PathBuf,
    overlay: PathBuf,
    live: PathBuf,
    base: PathBuf,
    socket: PathBuf,
    unit_dir: PathBuf,
}

fn config_home(paths: &Paths) -> PathBuf {
    let parent = paths.config.parent().unwrap_or_else(|| Path::new(""));
    if parent.file_name().and_then(|name| name.to_str()) == Some("iconize") {
        if let Some(grandparent) = parent.parent() {
            if !grandparent.as_os_str().is_empty() {
                return grandparent.to_path_buf();
            }
        }
    }
    if parent.as_os_str().is_empty() {
        PathBuf::from(".config")
    } else {
        parent.to_path_buf()
    }
}

fn base_path() -> PathBuf {
    let override_base = env::var("ICONIZE_RYOKU_BASE").unwrap_or_default();
    let override_base = override_base.trim();
    if !override_base.is_empty() {
        let root = if let Some(rest) = override_base.strip_prefix("~/") {
            env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(rest)
        } else {
            PathBuf::from(override_base)
        };
        return root.join("quickshell/shell/services/Tray.qml");
    }
    PathBuf::from("/usr/share/ryoku/config/quickshell/shell/services/Tray.qml")
}

fn socket_path() -> PathBuf {
    let runtime = env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    let runtime = runtime.trim();
    let root = if runtime.is_empty() {
        PathBuf::from("/tmp")
    } else {
        PathBuf::from(runtime)
    };
    root.join("ryoku-shell.sock")
}

fn layout(paths: &Paths) -> Layout {
    let config_home = config_home(paths);
    Layout {
        overlay: config_home.join("ryoku/user_edits/quickshell/shell/services/Tray.qml"),
        live: config_home.join("quickshell/shell/services/Tray.qml"),
        unit_dir: config_home.join("systemd/user"),
        config_home,
        base: base_path(),
        socket: socket_path(),
    }
}

fn read_text(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
}

fn base_text(layout: &Layout) -> Result<String, BoxError> {
    if layout.base.is_file() {
        return Ok(fs::read_to_string(&layout.base)?);
    }
    let live = read_text(&layout.live);
    if !live.is_empty() {
        return Ok(live);
    }
    Err("Не найден общий трей Ryoku (shell/services/Tray.qml)".into())
}

/// Plan every overlay write before touching anything: the generated
/// Tray.qml plus the palette overlay files. A manual file without the
/// Iconize marker is a conflict and is never overwritten.
fn overlay_changes(paths: &Paths, layout: &Layout) -> Result<Vec<(PathBuf, Vec<u8>)>, BoxError> {
    if is_symlink(&layout.overlay)
        || (layout.overlay.exists() && !read_text(&layout.overlay).contains(BEGIN))
    {
        return Err(format!(
            "В overlay уже есть пользовательский файл: {}",
            layout.overlay.display()
        )
        .into());
    }
    let mut changes: BTreeMap<PathBuf, Vec<u8>> = BTreeMap::new();
    changes.insert(
        layout.overlay.clone(),
        render_ryoku_tray(&base_text(layout)?)?.into_bytes(),
    );
    let config = load_config(paths)?;
    for (path, text) in crate::palette::overlay_files_for_tray(paths, &config)? {
        if path == layout.overlay {
            // Keep the tray hook (with the disconnect fix) unless the
            // palette version already carries it too.
            let ours = changes
                .get(&path)
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                .unwrap_or_default();
            if ours.contains("iconizeHasFrame")
                && !String::from_utf8_lossy(&text).contains("iconizeHasFrame")
            {
                continue;
            }
        }
        changes.insert(path, text);
    }
    let user_edits = layout.config_home.join("ryoku/user_edits");
    for (path, text) in &changes {
        if is_symlink(path) {
            return Err(format!(
                "В overlay уже есть пользовательский файл: {}",
                path.display()
            )
            .into());
        }
        let manual_qml = path.starts_with(&user_edits)
            && path.extension().and_then(|ext| ext.to_str()) == Some("qml")
            && path.is_file()
            && fs::read(path).ok().as_deref() != Some(text.as_slice())
            && !read_text(path).contains("Iconize");
        if manual_qml {
            return Err(format!(
                "В overlay уже есть пользовательский файл: {}",
                path.display()
            )
            .into());
        }
    }
    Ok(changes.into_iter().collect())
}

fn live_mirror(path: &Path, layout: &Layout) -> PathBuf {
    let user_edits = layout.config_home.join("ryoku/user_edits");
    match path.strip_prefix(&user_edits) {
        Ok(relative) => layout.config_home.join(relative),
        Err(_) => path.to_path_buf(),
    }
}

fn live_matches(changes: &[(PathBuf, Vec<u8>)], layout: &Layout) -> bool {
    changes.iter().all(|(path, content)| {
        fs::read(live_mirror(path, layout)).ok().as_deref() == Some(content.as_slice())
    })
}

/// Whether any planned overlay file is missing or differs on disk. Raw
/// bytes keep the binary shader and bridge files in stale detection.
fn plan_stale(changes: &[(PathBuf, Vec<u8>)]) -> bool {
    changes
        .iter()
        .any(|(path, content)| fs::read(path).ok().as_deref() != Some(content.as_slice()))
}

pub fn desktop() -> String {
    let names: Vec<String> = [
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_DESKTOP",
        "DESKTOP_SESSION",
    ]
    .iter()
    .map(|key| env::var(key).unwrap_or_default())
    .collect();
    for part in names.join(":").to_lowercase().split(':') {
        for name in [
            "KDE", "GNOME", "Xfce", "Cinnamon", "MATE", "LXQt", "Hyprland", "Sway", "Niri", "Ryoku",
        ] {
            if part.contains(&name.to_lowercase()) || (name == "KDE" && part.contains("plasma")) {
                return name.to_owned();
            }
        }
    }
    if env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        return "Hyprland".to_owned();
    }
    names
        .into_iter()
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| "Linux".to_owned())
}

fn detect_backend(layout: &Layout) -> Option<String> {
    let override_base = env::var("ICONIZE_RYOKU_BASE").unwrap_or_default();
    if !override_base.trim().is_empty() && layout.base.is_file() {
        return Some("ryoku".to_owned());
    }
    if layout.socket.exists() {
        return Some("ryoku".to_owned());
    }
    if sni_available() {
        return Some("sni".to_owned());
    }
    if layout.base.is_file() || layout.live.is_file() {
        return Some("ryoku".to_owned());
    }
    None
}

fn status_for(paths: &Paths, layout: &Layout, backend: Option<String>) -> TrayStatus {
    let overlay_installed = read_text(&layout.overlay).contains(BEGIN);
    let mut connected = false;
    let mut stale = false;
    let mut conflict = false;
    let mut error = String::new();
    match backend.as_deref() {
        Some("ryoku") => match overlay_changes(paths, layout) {
            Ok(changes) => {
                stale = overlay_installed && plan_stale(&changes);
                connected = overlay_installed && !stale && live_matches(&changes, layout);
            }
            Err(err) => {
                error = err.to_string();
                conflict = error.contains("пользовательский")
                    || error.to_lowercase().contains("conflict")
                    || error.to_lowercase().contains("manual");
                stale = overlay_installed;
            }
        },
        Some("sni") => connected = true,
        _ => {}
    }
    TrayStatus {
        supported: backend.is_some(),
        backend,
        desktop: desktop(),
        connected,
        overlay: layout.overlay.display().to_string(),
        overlay_installed,
        stale,
        conflict,
        error,
    }
}

pub fn status(paths: &Paths) -> TrayStatus {
    let layout = layout(paths);
    let backend = detect_backend(&layout);
    status_for(paths, &layout, backend)
}

type PendingChange = (PathBuf, Option<Vec<u8>>, Vec<u8>, u32);

fn publish_changes(changes: &[(PathBuf, Vec<u8>)]) -> Result<bool, BoxError> {
    let mut pending: Vec<PendingChange> = Vec::new();
    for (path, content) in changes {
        if is_symlink(path) {
            return Err(format!("Нельзя заменить ссылку {}", path.display()).into());
        }
        let old = if path.is_file() {
            Some(fs::read(path)?)
        } else if path.exists() {
            return Err(format!("Нельзя заменить {}", path.display()).into());
        } else {
            None
        };
        if old.as_deref() != Some(content.as_slice()) {
            let mode = fs::metadata(path)
                .map(|meta| meta.permissions().mode() & 0o777)
                .unwrap_or(0o644);
            pending.push((path.clone(), old, content.clone(), mode));
        }
    }
    let mut written: Vec<(PathBuf, Option<Vec<u8>>, u32)> = Vec::new();
    for (path, old, new, mode) in &pending {
        let current = if path.is_file() {
            Some(fs::read(path)?)
        } else {
            None
        };
        let result = if &current != old {
            Err(format!("Файл {} изменился. Повторите применение", path.display()).into())
        } else {
            publish(path, new, *mode)
                .map(|_| ())
                .map_err(BoxError::from)
        };
        if let Err(err) = result {
            for (done_path, done_old, done_mode) in written.iter().rev() {
                match done_old {
                    None => {
                        let _ = fs::remove_file(done_path);
                    }
                    Some(bytes) => {
                        let _ = publish(done_path, bytes, *done_mode);
                    }
                }
            }
            return Err(err);
        }
        written.push((path.clone(), old.clone(), *mode));
    }
    Ok(!written.is_empty())
}

fn find_executable(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let path = PathBuf::from(name);
        return is_executable(&path).then_some(path);
    }
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

struct CommandOutput {
    success: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Run a command directly (never through a shell) with a hard timeout.
fn run_timeout(
    program: &Path,
    args: &[String],
    timeout: Duration,
) -> Result<CommandOutput, BoxError> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdout_pipe = child.stdout.take();
    let stdout_thread = std::thread::spawn(move || {
        let mut data = Vec::new();
        if let Some(pipe) = stdout_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut data);
        }
        data
    });
    let mut stderr_pipe = child.stderr.take();
    let stderr_thread = std::thread::spawn(move || {
        let mut data = Vec::new();
        if let Some(pipe) = stderr_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut data);
        }
        data
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_thread.join();
                    let _ = stderr_thread.join();
                    return Err(format!("Команда {} не ответила вовремя", program.display()).into());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    };
    Ok(CommandOutput {
        success: status.success(),
        stdout: stdout_thread.join().unwrap_or_default(),
        stderr: stderr_thread.join().unwrap_or_default(),
    })
}

fn systemd_quote(value: &str) -> String {
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn systemd_path(path: &Path) -> String {
    path.display().to_string().replace('%', "%%")
}

fn unit_texts(layout: &Layout) -> (String, String) {
    let executable = find_executable("iconize")
        .or_else(|| env::current_exe().ok())
        .unwrap_or_else(|| PathBuf::from("iconize"));
    let service = format!(
        "[Unit]\nDescription=Iconize tray integration heal\nAfter=graphical-session.target\nConditionPathExists=%t/ryoku-shell.sock\n\n[Service]\nType=oneshot\nExecStart={} tray heal\n",
        systemd_quote(&executable.display().to_string())
    );
    let mut watch =
        String::from("[Unit]\nDescription=Watch Ryoku tray layer for Iconize\n\n[Path]\n");
    watch.push_str(&format!("PathChanged={}\n", systemd_path(&layout.base)));
    watch.push_str(&format!("PathChanged={}\n", systemd_path(&layout.live)));
    watch.push_str(&format!("PathChanged={}\n", systemd_path(&layout.overlay)));
    let store = env::var("ICONIZE_RYOKU_STORE_QML").unwrap_or_default();
    let store = store.trim();
    if !store.is_empty() {
        let store = PathBuf::from(store);
        watch.push_str(&format!("PathChanged={}\n", systemd_path(&store)));
        watch.push_str(&format!(
            "PathChanged={}\n",
            systemd_path(&store.join("inir/modules/iris/components/IrisBubbleFace.qml"))
        ));
    }
    // PathChanged (not PathExists) on the socket: heal runs when the
    // shell (re)starts and recreates it, not in a loop while it exists.
    watch.push_str("PathChanged=%t/ryoku-shell.sock\n");
    watch.push_str("Unit=iconize-tray-heal.service\n\n[Install]\nWantedBy=default.target\n");
    (service, watch)
}

fn publish_units(layout: &Layout) -> Result<bool, BoxError> {
    let (service, watch) = unit_texts(layout);
    let mut changed = publish(
        &layout.unit_dir.join("iconize-tray-heal.service"),
        service.as_bytes(),
        0o644,
    )?;
    changed = publish(
        &layout.unit_dir.join("iconize-tray-heal.path"),
        watch.as_bytes(),
        0o644,
    )? || changed;
    Ok(changed)
}

fn real_config_home() -> PathBuf {
    let xdg = env::var("XDG_CONFIG_HOME").unwrap_or_default();
    if !xdg.trim().is_empty() {
        return PathBuf::from(xdg.trim());
    }
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join(".config")
}

fn enable_units(layout: &Layout) {
    if env::var_os("ICONIZE_NO_SYSTEMD").is_some() {
        return;
    }
    // Only touch the user manager when the units were written where it
    // actually reads them (not into a test/temp config home).
    if layout.config_home != real_config_home() {
        return;
    }
    let Some(systemctl) = find_executable("systemctl") else {
        return;
    };
    let _ = run_timeout(
        &systemctl,
        &["--user".to_owned(), "daemon-reload".to_owned()],
        Duration::from_secs(10),
    );
    let _ = run_timeout(
        &systemctl,
        &[
            "--user".to_owned(),
            "enable".to_owned(),
            "--now".to_owned(),
            "iconize-tray-heal.path".to_owned(),
        ],
        Duration::from_secs(10),
    );
}

fn materialize() -> Result<bool, BoxError> {
    let Some(ryoku) = find_executable("ryoku") else {
        // Overlay is written; it applies on the next shell start.
        return Ok(false);
    };
    let output = run_timeout(&ryoku, &["materialize".to_owned()], Duration::from_secs(60))?;
    if !output.success {
        let detail = String::from_utf8_lossy(&output.stdout);
        let detail = if detail.trim().is_empty() {
            String::from_utf8_lossy(&output.stderr).trim().to_owned()
        } else {
            detail.trim().to_owned()
        };
        return Err(format!("ryoku materialize не удался: {detail}").into());
    }
    let (program, args) = match find_executable("ryoku-shell") {
        Some(shell) => (shell, vec!["reload".to_owned()]),
        None => (ryoku, vec!["reload".to_owned()]),
    };
    let output = run_timeout(&program, &args, Duration::from_secs(30))?;
    if !output.success {
        let detail = String::from_utf8_lossy(&output.stdout);
        let detail = if detail.trim().is_empty() {
            String::from_utf8_lossy(&output.stderr).trim().to_owned()
        } else {
            detail.trim().to_owned()
        };
        return Err(format!("Перезагрузка Ryoku не удалась: {detail}").into());
    }
    Ok(true)
}

fn install_inner(
    paths: &Paths,
    layout: &Layout,
    backend: Option<String>,
    _repair_palette: bool,
    allow_external: bool,
) -> Result<bool, BoxError> {
    match backend.as_deref() {
        Some("sni") => {
            let items = current_items(paths)?;
            publish_theme_overrides(paths, &items)
        }
        Some("ryoku") => {
            // Palette files are part of the same planned change set, so
            // heal also restores palette modules an update removed.
            let changes = overlay_changes(paths, layout)?;
            let live_stale = !live_matches(&changes, layout);
            let mut changed = publish_changes(&changes)?;
            let units_changed = publish_units(layout)?;
            changed = changed || units_changed;
            if allow_external && units_changed {
                enable_units(layout);
            }
            if allow_external && layout.socket.exists() && (changed || live_stale) && materialize()?
            {
                changed = true;
            }
            Ok(changed)
        }
        _ => Err("Трей не найден: нет ни Ryoku, ни StatusNotifierWatcher".into()),
    }
}

pub fn install(paths: &Paths) -> Result<bool, BoxError> {
    let layout = layout(paths);
    let backend = detect_backend(&layout);
    install_inner(paths, &layout, backend, false, true)
}

pub fn heal(paths: &Paths) -> Result<bool, BoxError> {
    let layout = layout(paths);
    let backend = detect_backend(&layout);
    install_inner(paths, &layout, backend, true, true)
}

pub fn aliases(app_id: &str, name: &str) -> Vec<String> {
    let mut values: BTreeSet<String> = BTreeSet::new();
    for value in [app_id, name] {
        let trimmed = value.trim().to_lowercase();
        if !trimmed.is_empty() {
            values.insert(trimmed);
        }
    }
    let bare = app_id
        .trim()
        .strip_suffix(".desktop")
        .unwrap_or(app_id.trim());
    if !bare.is_empty() {
        values.insert(bare.to_lowercase());
    }
    if ["org.", "com.", "io.", "net."]
        .iter()
        .any(|prefix| bare.starts_with(prefix))
    {
        if let Some(last) = bare.rsplit('.').next() {
            if !last.is_empty() {
                values.insert(last.to_lowercase());
            }
        }
    }
    values.into_iter().collect()
}

fn bare_icon_name(icon: &str) -> bool {
    let icon = icon.trim();
    !icon.is_empty() && !icon.contains('/') && !icon.contains('\\')
}

fn capability(icon_name: &str, _has_pixmap: bool, _icon_path: &str) -> String {
    if bare_icon_name(icon_name) {
        "replaceable".to_owned()
    } else {
        "preview-only".to_owned()
    }
}

fn normalize_capability(item: &TrayItem) -> String {
    match item.capability.trim().to_lowercase().as_str() {
        "replaceable" | "theme" => "replaceable".to_owned(),
        "preview-only" | "preview" | "pixmap" | "path" | "unknown" => "preview-only".to_owned(),
        _ => capability(&item.icon, false, ""),
    }
}

fn tray_aliases(config: &Config) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    if let Some(map) = config.value("tray").and_then(Value::as_object) {
        for (key, value) in map {
            let names = match value {
                Value::Array(items) => items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect(),
                Value::String(single) => vec![single.clone()],
                _ => Vec::new(),
            };
            out.push((key.clone(), names));
        }
    }
    out.sort_by(|a, b| {
        a.0.to_lowercase()
            .cmp(&b.0.to_lowercase())
            .then(a.0.cmp(&b.0))
    });
    out
}

fn tray_overrides(config: &Config) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(map) = config
        .value("trayIcons")
        .and_then(|settings| settings.get("overrides"))
        .and_then(Value::as_object)
    {
        for (key, value) in map {
            if let Some(icon) = value.as_str() {
                out.push((key.clone(), icon.to_owned()));
            }
        }
    }
    out.sort_by(|a, b| {
        a.0.to_lowercase()
            .cmp(&b.0.to_lowercase())
            .then(a.0.cmp(&b.0))
    });
    out
}

fn saved_id(item: &TrayItem, aliases_map: &[(String, Vec<String>)], ids: &[String]) -> String {
    // Same order as iconizeLookup in the overlay: per candidate (id,
    // then title/tooltip) an exact app id beats another app's alias.
    for candidate in [&item.app_id, &item.name] {
        let key = candidate
            .trim()
            .split('\n')
            .next()
            .unwrap_or("")
            .trim()
            .to_lowercase();
        if key.is_empty() {
            continue;
        }
        for id in ids {
            if id.to_lowercase() == key {
                return id.clone();
            }
        }
        for (id, names) in aliases_map {
            if names.iter().any(|name| name.to_lowercase() == key) {
                return id.clone();
            }
        }
    }
    String::new()
}

fn saved_ids(aliases_map: &[(String, Vec<String>)], overrides: &[(String, String)]) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for (id, _) in overrides {
        if !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    for (id, _) in aliases_map {
        if !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    ids
}

fn is_random_appindicator_id(value: &str) -> bool {
    value.len() == 10
        && value.chars().all(|ch| ch.is_ascii_alphanumeric())
        && value.chars().any(|ch| ch.is_ascii_uppercase())
        && value.chars().any(|ch| ch.is_ascii_lowercase())
}

fn is_chrome_status_icon(value: &str) -> bool {
    value
        .strip_prefix("chrome_status_icon_")
        .map(|rest| !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()))
        .unwrap_or(false)
}

fn strip_status_icon_suffix(value: &str) -> String {
    if let Some(at) = value.rfind("_status_icon_") {
        let rest = &value[at + "_status_icon_".len()..];
        if !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()) {
            return value[..at].to_owned();
        }
    }
    value.to_owned()
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%'
            && at + 2 < bytes.len()
            && (bytes[at + 1] as char).is_ascii_hexdigit()
            && (bytes[at + 2] as char).is_ascii_hexdigit()
        {
            let hex = &value[at + 1..at + 3];
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                at += 3;
                continue;
            }
        }
        out.push(bytes[at]);
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn file_url_to_path(value: &str) -> String {
    match value.strip_prefix("file://") {
        Some(rest) => percent_decode(rest),
        None => value.to_owned(),
    }
}

pub fn live_apps(items: &[TrayItem], config: &Config) -> Vec<LiveApp> {
    let aliases_map = tray_aliases(config);
    let overrides = tray_overrides(config);
    let ids = saved_ids(&aliases_map, &overrides);
    let mut result: Vec<LiveApp> = Vec::new();
    for item in items {
        let identity = item.app_id.trim().to_owned();
        let title = item
            .name
            .trim()
            .split('\n')
            .next()
            .unwrap_or("")
            .trim()
            .to_owned();
        if identity.is_empty() && title.is_empty() {
            continue;
        }
        let mut key = if identity.is_empty() {
            title.clone()
        } else {
            identity.clone()
        };
        if (key.starts_with("tray-icon tray app ")
            || is_chrome_status_icon(&identity)
            || is_random_appindicator_id(&key))
            && !title.is_empty()
        {
            key = title.clone();
        }
        let saved = saved_id(item, &aliases_map, &ids);
        if !saved.is_empty() {
            key = saved;
        }
        let name = if !title.is_empty() {
            title
        } else {
            let stripped = strip_status_icon_suffix(&identity);
            if stripped.is_empty() {
                key.clone()
            } else {
                stripped
            }
        };
        result.push(LiveApp {
            app_id: key,
            name,
            icon: file_url_to_path(item.icon.trim()),
            capability: normalize_capability(item),
        });
    }
    result.sort_by(|a, b| {
        a.app_id
            .to_lowercase()
            .cmp(&b.app_id.to_lowercase())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.icon.cmp(&b.icon))
    });
    result
}

fn sort_items(items: &mut Vec<TrayItem>) {
    items.sort_by(|a, b| {
        a.app_id
            .to_lowercase()
            .cmp(&b.app_id.to_lowercase())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.icon.cmp(&b.icon))
            .then_with(|| a.capability.cmp(&b.capability))
    });
    items.dedup();
}

fn json_string(map: &Map<String, Value>, key: &str) -> String {
    map.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn parse_socket_frame(data: &[u8]) -> Result<Vec<TrayItem>, BoxError> {
    let frame: Value = serde_json::from_slice(data)?;
    let items = frame
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| -> BoxError { "Invalid tray frame".into() })?;
    let mut result = Vec::new();
    for item in items {
        let Some(map) = item.as_object() else {
            continue;
        };
        let tooltip_title = {
            let direct = json_string(map, "tooltipTitle");
            if !direct.is_empty() {
                direct
            } else {
                map.get("tooltip")
                    .and_then(Value::as_object)
                    .map(|tooltip| json_string(tooltip, "title"))
                    .unwrap_or_default()
            }
        };
        let title = json_string(map, "title");
        let name = if !title.trim().is_empty() {
            title
        } else {
            tooltip_title
                .trim()
                .split('\n')
                .next()
                .unwrap_or("")
                .trim()
                .to_owned()
        };
        let id = json_string(map, "id");
        let service = json_string(map, "service");
        let app_id = if !id.trim().is_empty() {
            id
        } else if !name.is_empty() {
            name.clone()
        } else {
            service.rsplit('/').next().unwrap_or("").to_owned()
        };
        if app_id.trim().is_empty() && name.is_empty() {
            continue;
        }
        let icon_name = json_string(map, "iconName");
        let icon_path = json_string(map, "iconPath");
        let has_pixmap = match map.get("iconPixmap") {
            Some(Value::Bool(value)) => *value,
            Some(Value::Array(values)) => !values.is_empty(),
            _ => false,
        };
        let icon = if !icon_path.trim().is_empty() {
            file_url_to_path(icon_path.trim())
        } else {
            file_url_to_path(icon_name.trim())
        };
        result.push(TrayItem {
            app_id,
            name,
            icon,
            capability: capability(&icon_name, has_pixmap, &icon_path),
        });
    }
    sort_items(&mut result);
    Ok(result)
}

fn read_socket_frame(layout: &Layout) -> Result<Vec<TrayItem>, BoxError> {
    let mut stream = UnixStream::connect(&layout.socket)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    stream.write_all(b"subscribe tray\n")?;
    let mut data: Vec<u8> = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..read]);
        if data.len() > MAX_FRAME_BYTES {
            return Err("Oversized tray frame".into());
        }
        if data.contains(&b'\n') {
            break;
        }
    }
    let line = data.split(|byte| *byte == b'\n').next().unwrap_or(&[]);
    if line.is_empty() {
        return Err("Ryoku tray socket closed".into());
    }
    parse_socket_frame(line)
}

fn busctl_json(args: &[String]) -> Result<Value, BoxError> {
    let program = find_executable("busctl").unwrap_or_else(|| PathBuf::from("busctl"));
    let mut full: Vec<String> = vec!["--user".to_owned(), "--json=short".to_owned()];
    full.extend(args.iter().cloned());
    let output = run_timeout(&program, &full, Duration::from_secs(3))?;
    if !output.success {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if detail.is_empty() {
            "busctl failed".into()
        } else {
            detail.into()
        });
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn variant_data(value: &Value) -> Value {
    if let Some(map) = value.as_object() {
        if map.contains_key("type") {
            if let Some(data) = map.get("data") {
                return variant_data(data);
            }
        }
    }
    value.clone()
}

fn sni_available() -> bool {
    static CACHE: OnceLock<Mutex<(Option<Instant>, bool)>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new((None, false)));
    if let Ok(guard) = cache.lock() {
        if let Some(at) = guard.0 {
            if at.elapsed() < Duration::from_secs(5) {
                return guard.1;
            }
        }
    }
    let available = busctl_json(&[
        "call".to_owned(),
        "org.freedesktop.DBus".to_owned(),
        "/org/freedesktop/DBus".to_owned(),
        "org.freedesktop.DBus".to_owned(),
        "NameHasOwner".to_owned(),
        "s".to_owned(),
        "org.kde.StatusNotifierWatcher".to_owned(),
    ])
    .map(|value| variant_data(&value).as_bool().unwrap_or(false))
    .unwrap_or(false);
    if let Ok(mut guard) = cache.lock() {
        *guard = (Some(Instant::now()), available);
    }
    available
}

fn props_map(value: &Value) -> Map<String, Value> {
    match variant_data(value) {
        Value::Object(map) => map,
        Value::Array(items) => {
            let mut map = Map::new();
            for item in items {
                match variant_data(&item) {
                    Value::Object(entry) => map.extend(entry),
                    Value::Array(pair) if pair.len() == 2 => {
                        if let Some(key) = pair[0].as_str() {
                            map.insert(key.to_owned(), pair[1].clone());
                        }
                    }
                    _ => {}
                }
            }
            map
        }
        _ => Map::new(),
    }
}

fn prop_string(props: &Map<String, Value>, key: &str) -> String {
    props
        .get(key)
        .map(variant_data)
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for byte in data {
        crc ^= *byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for byte in data {
        a = (a + *byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_data = Vec::with_capacity(4 + data.len());
    crc_data.extend_from_slice(kind);
    crc_data.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
}

/// Minimal PNG encoder for SNI pixmaps (ARGB32 in, RGBA PNG out), so a
/// pixmap-only item still gets a preview file without extra crates.
fn png_from_argb(width: u32, height: u32, data: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || width > 1024 || height > 1024 {
        return None;
    }
    let pixels = (width as usize).checked_mul(height as usize)?;
    if pixels > 1_048_576 || data.len() < pixels.checked_mul(4)? {
        return None;
    }
    let mut raw: Vec<u8> = Vec::with_capacity((width as usize * 4 + 1) * height as usize);
    for y in 0..height as usize {
        raw.push(0);
        for x in 0..width as usize {
            let at = (y * width as usize + x) * 4;
            let (alpha, red, green, blue) = (data[at], data[at + 1], data[at + 2], data[at + 3]);
            raw.extend_from_slice(&[red, green, blue, alpha]);
        }
    }
    let mut zlib: Vec<u8> = vec![0x78, 0x01];
    let chunks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (index, chunk) in chunks.iter().enumerate() {
        zlib.push(if index + 1 == chunks.len() { 1 } else { 0 });
        let len = chunk.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(chunk);
    }
    if chunks.is_empty() {
        zlib.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    let mut png: Vec<u8> = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr: Vec<u8> = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    png_chunk(&mut png, b"IHDR", &ihdr);
    png_chunk(&mut png, b"IDAT", &zlib);
    png_chunk(&mut png, b"IEND", &[]);
    Some(png)
}

fn fnv1a(data: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in data {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn decode_pixmap(paths: &Paths, service_id: &str, props: &Map<String, Value>) -> String {
    let Some(raw) = props.get("IconPixmap") else {
        return String::new();
    };
    let pixmaps = variant_data(raw);
    let Some(entries) = pixmaps.as_array() else {
        return String::new();
    };
    let mut best: Option<(u32, u32, Vec<u8>)> = None;
    for entry in entries {
        let entry = variant_data(entry);
        let Some(parts) = entry.as_array() else {
            continue;
        };
        if parts.len() < 3 {
            continue;
        }
        let width = variant_data(&parts[0]).as_i64().unwrap_or(0);
        let height = variant_data(&parts[1]).as_i64().unwrap_or(0);
        if width <= 0 || height <= 0 {
            continue;
        }
        let bytes_value = variant_data(&parts[2]);
        let Some(bytes) = bytes_value.as_array() else {
            continue;
        };
        let data: Vec<u8> = bytes
            .iter()
            .map(|byte| variant_data(byte).as_i64().unwrap_or(0).clamp(0, 255) as u8)
            .collect();
        let area = (width as u64) * (height as u64);
        let best_area = best
            .as_ref()
            .map(|(w, h, _)| (*w as u64) * (*h as u64))
            .unwrap_or(0);
        if area > best_area {
            best = Some((width as u32, height as u32, data));
        }
    }
    let Some((width, height, data)) = best else {
        return String::new();
    };
    let Some(png) = png_from_argb(width, height, &data) else {
        return String::new();
    };
    let root = paths
        .cache
        .parent()
        .map(Path::to_path_buf)
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| paths.data.clone());
    let mut seed = service_id.as_bytes().to_vec();
    seed.extend_from_slice(&data);
    let path = root
        .join("tray-pixmaps")
        .join(format!("{:016x}.png", fnv1a(&seed)));
    if path.is_file() {
        return path.display().to_string();
    }
    match publish(&path, &png, 0o644) {
        Ok(_) => path.display().to_string(),
        Err(_) => String::new(),
    }
}

fn theme_icon_file(theme_path: &str, icon_name: &str) -> String {
    if theme_path.is_empty() || !bare_icon_name(icon_name) {
        return String::new();
    }
    let root = Path::new(theme_path);
    for ext in ["png", "svg", "xpm"] {
        let direct = root.join(format!("{icon_name}.{ext}"));
        if direct.is_file() {
            return direct.display().to_string();
        }
    }
    let mut subdirs: Vec<PathBuf> = fs::read_dir(root)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| path.is_dir())
                .collect()
        })
        .unwrap_or_default();
    subdirs.sort();
    for subdir in subdirs {
        for ext in ["png", "svg", "xpm"] {
            let candidate = subdir.join("apps").join(format!("{icon_name}.{ext}"));
            if candidate.is_file() {
                return candidate.display().to_string();
            }
        }
    }
    String::new()
}

fn sni_item(paths: &Paths, service_id: &str, props: &Map<String, Value>) -> TrayItem {
    let icon_name = prop_string(props, "IconName");
    let theme_path = prop_string(props, "IconThemePath");
    let tooltip_title = props
        .get("ToolTip")
        .map(variant_data)
        .and_then(|value| value.as_array().cloned())
        .and_then(|parts| parts.get(2).map(variant_data))
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default();
    let title = prop_string(props, "Title");
    let name = if !title.trim().is_empty() {
        title
    } else {
        tooltip_title
            .trim()
            .split('\n')
            .next()
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let id = prop_string(props, "Id");
    let app_id = if !id.trim().is_empty() {
        id
    } else if !name.is_empty() {
        name.clone()
    } else {
        service_id.rsplit('/').next().unwrap_or("").to_owned()
    };
    let pixmap_path = decode_pixmap(paths, service_id, props);
    let has_pixmap = !pixmap_path.is_empty();
    let icon = if has_pixmap {
        pixmap_path
    } else if icon_name.starts_with("file://") || icon_name.starts_with('/') {
        file_url_to_path(icon_name.trim())
    } else {
        let themed = theme_icon_file(&theme_path, &icon_name);
        if themed.is_empty() {
            icon_name.clone()
        } else {
            themed
        }
    };
    TrayItem {
        app_id,
        name,
        capability: capability(&icon_name, has_pixmap, &icon),
        icon,
    }
}

fn sni_items(paths: &Paths) -> Result<Vec<TrayItem>, BoxError> {
    let registered = busctl_json(&[
        "get-property".to_owned(),
        "org.kde.StatusNotifierWatcher".to_owned(),
        "/StatusNotifierWatcher".to_owned(),
        "org.kde.StatusNotifierWatcher".to_owned(),
        "RegisteredStatusNotifierItems".to_owned(),
    ])?;
    let services: Vec<String> = variant_data(&registered)
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| variant_data(item).as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let mut items = Vec::new();
    for service_id in services {
        let Some(slash) = service_id.find('/') else {
            continue;
        };
        let (bus_name, object_path) = service_id.split_at(slash);
        if bus_name.is_empty() || object_path.len() < 2 {
            continue;
        }
        let Ok(reply) = busctl_json(&[
            "call".to_owned(),
            bus_name.to_owned(),
            object_path.to_owned(),
            "org.freedesktop.DBus.Properties".to_owned(),
            "GetAll".to_owned(),
            "s".to_owned(),
            "org.kde.StatusNotifierItem".to_owned(),
        ]) else {
            continue;
        };
        let props = props_map(&reply);
        let item = sni_item(paths, &service_id, &props);
        if !item.app_id.trim().is_empty() || !item.name.is_empty() {
            items.push(item);
        }
    }
    sort_items(&mut items);
    Ok(items)
}

pub fn current_items(paths: &Paths) -> Result<Vec<TrayItem>, BoxError> {
    let layout = layout(paths);
    if layout.socket.exists() {
        match read_socket_frame(&layout) {
            Ok(items) => return Ok(items),
            Err(socket_error) => match sni_items(paths) {
                Ok(items) => return Ok(items),
                Err(sni_error) => {
                    return Err(format!(
                        "Ryoku tray socket: {socket_error}; StatusNotifierWatcher: {sni_error}"
                    )
                    .into());
                }
            },
        }
    }
    sni_items(paths)
}

fn override_for(item: &TrayItem, config: &Config) -> String {
    let aliases_map = tray_aliases(config);
    let overrides = tray_overrides(config);
    let ids = saved_ids(&aliases_map, &overrides);
    let saved = saved_id(item, &aliases_map, &ids);
    overrides
        .iter()
        .find(|(id, _)| *id == saved)
        .map(|(_, icon)| icon.clone())
        .unwrap_or_default()
}

fn valid_theme_icon_name(icon: &str) -> bool {
    !icon.is_empty()
        && icon
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '+' | '-'))
}

/// Publish bare-IconName replacements into the user hicolor theme.
/// The prepared override image is copied to each standard size; hosts
/// scale it, which keeps this free of image-resizing dependencies.
fn publish_theme_overrides(paths: &Paths, items: &[TrayItem]) -> Result<bool, BoxError> {
    let config = load_config(paths)?;
    let data_home = paths
        .data
        .parent()
        .map(Path::to_path_buf)
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| paths.data.clone());
    let icons_root = data_home.join("icons");
    let mut desired: BTreeMap<PathBuf, Vec<u8>> = BTreeMap::new();
    for item in items {
        if normalize_capability(item) != "replaceable" {
            continue;
        }
        // TrayItem.icon may already be a resolved theme file; the bare
        // name is its file stem in that case.
        let icon_name = if bare_icon_name(&item.icon) {
            item.icon.trim().to_owned()
        } else {
            Path::new(&item.icon)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("")
                .to_owned()
        };
        if !valid_theme_icon_name(&icon_name) {
            continue;
        }
        let override_icon = override_for(item, &config);
        if override_icon.is_empty() || !Path::new(&override_icon).is_file() {
            continue;
        }
        let bytes = fs::read(&override_icon)?;
        let ext = Path::new(&override_icon)
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_lowercase())
            .filter(|ext| ext.chars().all(|ch| ch.is_ascii_alphanumeric()))
            .unwrap_or_else(|| "png".to_owned());
        for size in [16, 22, 24, 32, 48, 64, 128, 256] {
            let path = icons_root
                .join("hicolor")
                .join(format!("{size}x{size}"))
                .join("apps")
                .join(format!("{icon_name}.{ext}"));
            desired.insert(path, bytes.clone());
        }
    }
    let manifest = paths.data.join("theme-overrides.json");
    let old: Vec<String> = fs::read(&manifest)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let mut changed = false;
    for raw in old {
        let path = PathBuf::from(&raw);
        if !desired.contains_key(&path)
            && path.starts_with(&icons_root)
            && fs::remove_file(&path).is_ok()
        {
            changed = true;
        }
    }
    for (path, bytes) in &desired {
        changed = publish(path, bytes, 0o644)? || changed;
    }
    let manifest_text = serde_json::to_string(
        &desired
            .keys()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>(),
    )?;
    changed = publish(&manifest, manifest_text.as_bytes(), 0o600)? || changed;
    if changed {
        if let Some(cache_tool) = find_executable("gtk-update-icon-cache")
            .or_else(|| find_executable("gtk4-update-icon-cache"))
        {
            let _ = run_timeout(
                &cache_tool,
                &[
                    "-f".to_owned(),
                    "-t".to_owned(),
                    icons_root.join("hicolor").display().to_string(),
                ],
                Duration::from_secs(15),
            );
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            loop {
                let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
                let path = env::temp_dir().join(format!(
                    "iconize-tray-test-{label}-{}-{counter}",
                    std::process::id()
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("temp dir: {error}"),
                }
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const SAMPLE_TRAY: &str = "pragma Singleton\n\nimport QtQuick\nimport Quickshell\nimport Ryoku.Ui\n\nSingleton {\n    id: root\n\n    property var items: []\n\n    function apply(frame) {\n        root.items = frame &&\n            Array.isArray(frame.items) ? frame.items : [];\n    }\n\n    function disconnectHost() {\n        root.items = [];\n    }\n}\n";

    fn test_paths(root: &Path) -> Paths {
        Paths {
            config: root.join("config/iconize/config.json"),
            data: root.join("data/iconize"),
            icons: root.join("data/iconize/icons"),
            cache: root.join("cache/iconize/downloads"),
            user_apps: root.join("data/applications"),
            search_dirs: Vec::new(),
            theme_roots: Vec::new(),
        }
    }

    fn test_layout(root: &Path) -> Layout {
        let config_home = root.join("config");
        Layout {
            overlay: config_home.join("ryoku/user_edits/quickshell/shell/services/Tray.qml"),
            live: config_home.join("quickshell/shell/services/Tray.qml"),
            unit_dir: config_home.join("systemd/user"),
            config_home,
            base: root.join("base/quickshell/shell/services/Tray.qml"),
            socket: root.join("run/ryoku-shell.sock"),
        }
    }

    fn write_file(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    #[test]
    fn render_overlay_from_fixture_is_idempotent_and_resets() {
        let rendered = render_ryoku_tray(SAMPLE_TRAY).unwrap();
        assert_eq!(rendered.matches(BEGIN).count(), 1);
        assert_eq!(rendered.matches("import Quickshell.Io").count(), 1);
        assert!(rendered.contains("root.items = root.iconizeApply("));
        assert!(rendered.contains("/iconize/config.json"));
        // Reset path: raw frame is kept and reapplied without overrides.
        assert!(rendered.contains("root.iconizeRawItems = Array.isArray(items)"));
        assert!(rendered.contains("root.items = root.iconizeApply(root.iconizeRawItems)"));
        // Disconnect path: raw frame is cleared, so a config reload
        // cannot resurrect the custom icon after the host drops.
        assert!(rendered.contains(DISCONNECT_SNIPPET));
        assert!(rendered.contains("if (root.iconizeHasFrame)"));
        assert_eq!(render_ryoku_tray(&rendered).unwrap(), rendered);
    }

    #[test]
    fn install_overlay_stale_and_heal() {
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let dir = TempDir::new("install");
        let paths = test_paths(&dir.0);
        let layout = test_layout(&dir.0);
        std::env::set_var("ICONIZE_RYOKU_STORE_QML", dir.0.join("store"));
        std::env::set_var("ICONIZE_RYOKU_BASE", dir.0.join("base"));
        write_file(&layout.base, SAMPLE_TRAY);
        let backend = Some("ryoku".to_owned());
        assert!(install_inner(&paths, &layout, backend.clone(), false, false).unwrap());
        assert!(layout.overlay.is_file());
        assert_eq!(read_text(&layout.overlay).matches(BEGIN).count(), 1);
        assert!(!layout.live.exists());
        let status = status_for(&paths, &layout, backend.clone());
        assert!(status.overlay_installed);
        assert!(!status.stale);
        assert!(!status.conflict);
        assert!(!install_inner(&paths, &layout, backend.clone(), false, false).unwrap());

        write_file(&layout.live, &read_text(&layout.overlay));
        assert!(status_for(&paths, &layout, backend.clone()).connected);

        write_file(
            &layout.base,
            &format!("{SAMPLE_TRAY}// upstream tray change\n"),
        );
        assert!(status_for(&paths, &layout, backend.clone()).stale);
        assert!(install_inner(&paths, &layout, backend.clone(), true, false).unwrap());
        assert!(read_text(&layout.overlay).contains("// upstream tray change"));
        assert_eq!(read_text(&layout.overlay).matches(BEGIN).count(), 1);
        assert!(!status_for(&paths, &layout, backend).stale);
        std::env::remove_var("ICONIZE_RYOKU_STORE_QML");
        std::env::remove_var("ICONIZE_RYOKU_BASE");
    }

    #[test]
    fn manual_overlay_conflict_is_not_overwritten() {
        let dir = TempDir::new("conflict");
        let paths = test_paths(&dir.0);
        let layout = test_layout(&dir.0);
        write_file(&layout.base, SAMPLE_TRAY);
        write_file(&layout.overlay, "// manual fork, hands off\n");
        let backend = Some("ryoku".to_owned());
        let status = status_for(&paths, &layout, backend.clone());
        assert!(status.conflict);
        assert!(!status.overlay_installed);
        assert!(install_inner(&paths, &layout, backend, false, false).is_err());
        assert_eq!(read_text(&layout.overlay), "// manual fork, hands off\n");
    }

    #[test]
    fn tray_plan_publishes_qsb_and_stale_detection_sees_it() {
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let dir = TempDir::new("qsb");
        let paths = test_paths(&dir.0);
        let layout = test_layout(&dir.0);
        std::env::set_var("ICONIZE_RYOKU_STORE_QML", dir.0.join("store"));
        std::env::set_var("ICONIZE_RYOKU_BASE", dir.0.join("base"));
        write_file(&layout.base, SAMPLE_TRAY);
        write_file(
            &paths.config,
            "{\"overrides\":{},\"scales\":{},\"sources\":{},\"palette\":{\"tray\":true}}\n",
        );
        write_file(
            &dir.0
                .join("store")
                .join("inir/modules/iris/components/IrisTrayIcon.qml"),
            "import QtQuick\nIconImage {\n    layer.enabled: IrisStyle.light && root.template\n    layer.effect: MultiEffect { brightness: -1 }\n}",
        );
        write_file(
            &dir.0
                .join("store")
                .join("inir/modules/iris/components/IrisBubbleFace.qml"),
            "import QtQuick\nItem { IrisTrayIcon { source: TrayService.getSafeIcon(root.trayItem) } }",
        );
        assert!(!layout.overlay.exists());
        let overlay_root = layout.config_home.join("ryoku/user_edits/quickshell");
        let qsb = overlay_root.join("IconizePalette/palette.frag.qsb");
        let panel = overlay_root.join("inir/modules/iris/components/IrisBubbleFace.qml");
        let plan = overlay_changes(&paths, &layout).unwrap();
        let planned_qsb = plan
            .iter()
            .find(|(path, _)| *path == qsb)
            .expect("qsb in tray plan")
            .1
            .clone();
        assert!(!planned_qsb.is_empty());
        assert!(plan.iter().any(|(path, content)| *path == panel
            && String::from_utf8_lossy(content)
                .contains("IconizeTray.Tray.iconizeSource(root.trayItem)")));

        let backend = Some("ryoku".to_owned());
        assert!(install_inner(&paths, &layout, backend.clone(), true, false).unwrap());
        assert_eq!(fs::read(&qsb).unwrap(), planned_qsb);
        assert!(!status_for(&paths, &layout, backend.clone()).stale);

        fs::remove_file(&qsb).unwrap();
        assert!(status_for(&paths, &layout, backend.clone()).stale);
        assert!(install_inner(&paths, &layout, backend.clone(), true, false).unwrap());
        assert_eq!(fs::read(&qsb).unwrap(), planned_qsb);
        assert!(!status_for(&paths, &layout, backend.clone()).stale);

        fs::write(&qsb, b"corrupt").unwrap();
        assert!(status_for(&paths, &layout, backend.clone()).stale);
        assert!(install_inner(&paths, &layout, backend.clone(), true, false).unwrap());
        assert_eq!(fs::read(&qsb).unwrap(), planned_qsb);
        assert!(!status_for(&paths, &layout, backend).stale);
        std::env::remove_var("ICONIZE_RYOKU_STORE_QML");
        std::env::remove_var("ICONIZE_RYOKU_BASE");
    }

    #[test]
    fn publish_changes_rolls_back_written_files_on_error() {
        let dir = TempDir::new("rollback");
        let good = dir.0.join("overlay/good.qml");
        write_file(&good, "old\n");
        let blocker = dir.0.join("blocker");
        write_file(&blocker, "not a directory\n");
        let changes = vec![
            (good.clone(), b"new\n".to_vec()),
            (blocker.join("child.qml"), b"bad\n".to_vec()),
        ];
        assert!(publish_changes(&changes).is_err());
        assert_eq!(read_text(&good), "old\n");
    }

    #[test]
    fn watcher_includes_socket_path() {
        let dir = TempDir::new("watcher");
        let layout = test_layout(&dir.0);
        let (service, watch) = unit_texts(&layout);
        assert!(watch.contains("PathChanged=%t/ryoku-shell.sock"));
        assert!(!watch.contains("PathExists=%t/ryoku-shell.sock"));
        assert!(watch.contains(&format!("PathChanged={}", layout.base.display())));
        assert!(watch.contains(&format!("PathChanged={}", layout.live.display())));
        assert!(watch.contains(&format!("PathChanged={}", layout.overlay.display())));
        assert!(service.contains("ConditionPathExists=%t/ryoku-shell.sock"));
    }

    #[test]
    fn aliases_and_live_apps_matching() {
        assert_eq!(
            aliases("org.mozilla.zen.desktop", "Zen Browser"),
            vec![
                "org.mozilla.zen",
                "org.mozilla.zen.desktop",
                "zen",
                "zen browser"
            ]
        );
        let mut config = Config::default();
        config.set_value("tray", serde_json::json!({"ChatGPT": ["chatgpt"]}));
        config.set_value(
            "trayIcons",
            serde_json::json!({"overrides": {"ChatGPT": "/tmp/chat.png"}}),
        );
        let items = vec![
            TrayItem {
                app_id: "chrome_status_icon_2".to_owned(),
                name: "ChatGPT".to_owned(),
                icon: "/host.png".to_owned(),
                capability: "preview-only".to_owned(),
            },
            TrayItem {
                app_id: "88fP4MzUb4".to_owned(),
                name: "warp-taskbar".to_owned(),
                icon: "warp".to_owned(),
                capability: "replaceable".to_owned(),
            },
            TrayItem {
                app_id: "steam".to_owned(),
                name: "Steam".to_owned(),
                icon: "steam_tray_mono".to_owned(),
                capability: "theme".to_owned(),
            },
        ];
        let apps = live_apps(&items, &config);
        let ids: Vec<&str> = apps.iter().map(|app| app.app_id.as_str()).collect();
        assert_eq!(ids, vec!["ChatGPT", "steam", "warp-taskbar"]);
        assert_eq!(apps[1].capability, "replaceable");
    }

    #[test]
    fn preview_only_capability() {
        assert_eq!(capability("steam_tray_mono", false, ""), "replaceable");
        assert_eq!(capability("", true, "/tmp/pixmap.png"), "preview-only");
        assert_eq!(capability("/opt/app/icon.png", false, ""), "preview-only");
        assert_eq!(
            capability("file:///opt/app/icon.png", false, ""),
            "preview-only"
        );
        assert_eq!(capability("", false, ""), "preview-only");
        let item = TrayItem {
            app_id: "discord".to_owned(),
            name: "Discord".to_owned(),
            icon: "/tmp/discord.png".to_owned(),
            capability: "pixmap".to_owned(),
        };
        assert_eq!(
            live_apps(&[item], &Config::default())[0].capability,
            "preview-only"
        );
    }
}
