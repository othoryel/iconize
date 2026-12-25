//! Desktop-independent logic for the Iconize comparison canvas.
//!
//! This module ports `iconize/studio.py` and the small pieces of the
//! Python CLI, palette and library code that the studio surface depends
//! on. Data formats are kept compatible with the Python implementation:
//! Ryoku pins are read from `ryoku/shell.json`, saved packs from
//! `packs.json`, and pack artwork is materialised under
//! `library-assets/<sha256>.png` with mode `0600`.

use crate::config::{publish, BoxError, Config};
use crate::core::{normalize_scale, Paths};
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::{ExtendedColorType, ImageEncoder, Rgba, RgbaImage};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const CANVAS: u32 = 1024;
pub const BASE: u32 = 512;
pub const DEFAULT_PALETTE: [&str; 2] = ["#000000", "#FFFFFF"];

/// One application as the comparison canvas needs it.
///
/// The GUI/CLI layer converts its own app records into this shape; the
/// studio logic itself only ever looks at the id, the display name and
/// the icon value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StudioApp {
    pub app_id: String,
    pub name: String,
    pub icon: String,
    pub original_icon: String,
}

/// One artwork variant offered from a saved pack.
#[derive(Clone, Debug, PartialEq)]
pub struct Variant {
    pub pack: String,
    pub path: PathBuf,
    pub scale: f64,
}

/// Palette colour mapping applied to a preview or an exported PNG.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteEffect {
    pub colors: Vec<String>,
    pub discrete: bool,
}

/// The `palette` section of the config, normalised like Python's
/// `palette.settings`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteSettings {
    pub colors: Vec<String>,
    pub dock: bool,
    pub tray: bool,
    pub panel: bool,
    pub discrete: bool,
    pub wallpaper: bool,
}

impl Default for PaletteSettings {
    fn default() -> Self {
        Self {
            colors: DEFAULT_PALETTE
                .iter()
                .map(|color| color.to_string())
                .collect(),
            dock: false,
            tray: false,
            panel: false,
            discrete: false,
            wallpaper: false,
        }
    }
}

/// Approximate Python's `str.casefold` for the identifiers and titles
/// handled here. Rust lowercasing already covers most cases; the sharp
/// s and final sigma are folded the way Python folds them.
pub fn casefold(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            'ß' | 'ẞ' => folded.push_str("ss"),
            'ς' => folded.push('σ'),
            _ => folded.extend(ch.to_lowercase()),
        }
    }
    folded
}

/// Token filter used by the app list: every whitespace-separated word of
/// the query must appear in the name or the app id, case-insensitively.
pub fn matches_text(name: &str, app_id: &str, query: &str) -> bool {
    let text = casefold(&format!("{name} {app_id}"));
    casefold(query)
        .split_whitespace()
        .all(|word| text.contains(word))
}

fn finish_neighbours(
    apps: &[StudioApp],
    selected: &StudioApp,
    chosen: Option<&HashSet<String>>,
) -> Vec<StudioApp> {
    let mut group: Vec<StudioApp> = apps
        .iter()
        .filter(|app| {
            app.app_id != selected.app_id
                && chosen.is_none_or(|chosen| chosen.contains(&app.app_id))
        })
        .take(6)
        .cloned()
        .collect();
    let at = group.len().min(group.len().div_ceil(2));
    group.insert(at, selected.clone());
    group
}

/// Apps shown next to the selected one in the dock preview.
///
/// With no manual `chosen` set, Ryoku's pin order wins: pinned apps are
/// shown in pin order (ids that literally end in `.desktop` keep their
/// identity, other ids may carry the suffix), windowed to seven around
/// the selected app when it is pinned itself. Otherwise up to six other
/// apps are shown with the selected one inserted in the middle.
pub fn neighbours(
    apps: &[StudioApp],
    selected: &StudioApp,
    chosen: Option<&HashSet<String>>,
    pins: &[String],
) -> Vec<StudioApp> {
    if chosen.is_none() && !pins.is_empty() {
        let mut by_id: HashMap<String, &StudioApp> = HashMap::new();
        for app in apps {
            by_id.insert(casefold(&app.app_id), app);
        }
        let mut keys: Vec<String> = Vec::new();
        for raw in pins {
            let mut key = casefold(raw);
            if !by_id.contains_key(&key) {
                if let Some(stripped) = key.strip_suffix(".desktop") {
                    key = stripped.to_string();
                }
            }
            if by_id.contains_key(&key) && !keys.contains(&key) {
                keys.push(key);
            }
        }
        if !keys.is_empty() {
            let group: Vec<StudioApp> = keys.iter().map(|key| by_id[key].clone()).collect();
            let active = casefold(&selected.app_id);
            if let Some(index) = keys.iter().position(|key| *key == active) {
                let start = index.saturating_sub(3).min(keys.len().saturating_sub(7));
                let end = (start + 7).min(group.len());
                return group[start..end].to_vec();
            }
            return finish_neighbours(&group, selected, None);
        }
    }
    finish_neighbours(apps, selected, chosen)
}

/// Ryoku's shell config, next to the Iconize config directory:
/// `<config-home>/ryoku/shell.json` for a config at
/// `<config-home>/iconize/config.json`.
pub fn pin_path(paths: &Paths) -> PathBuf {
    paths
        .config
        .ancestors()
        .nth(2)
        .map(|root| root.join("ryoku").join("shell.json"))
        .unwrap_or_else(|| PathBuf::from("ryoku").join("shell.json"))
}

/// Pinned app ids from Ryoku's top-level dock, independently of its
/// current design. Anything unexpected yields no pins.
pub fn parse_pins(text: &str) -> Vec<String> {
    let Ok(data) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let Some(ids) = data
        .get("dock")
        .and_then(|dock| dock.get("pinned"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    ids.iter()
        .filter_map(Value::as_str)
        .filter(|key| !key.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn pins_from(path: &Path) -> Vec<String> {
    match fs::read_to_string(path) {
        Ok(text) => parse_pins(&text),
        Err(_) => Vec::new(),
    }
}

pub fn pins(paths: &Paths) -> Vec<String> {
    pins_from(&pin_path(paths))
}

fn is_hex_color(text: &str) -> bool {
    text.len() == 7 && text.starts_with('#') && text[1..].chars().all(|ch| ch.is_ascii_hexdigit())
}

fn parse_hex_color(text: &str) -> Result<[u8; 3], BoxError> {
    if !is_hex_color(text) {
        return Err(format!("Некорректный цвет палитры: {text}").into());
    }
    let channel = |range: std::ops::Range<usize>| {
        u8::from_str_radix(&text[range], 16).map_err(|error| -> BoxError { Box::new(error) })
    };
    Ok([channel(1..3)?, channel(3..5)?, channel(5..7)?])
}

/// Normalised palette settings from the config. Colours must be two to
/// five `#RRGGBB` strings or the black-and-white preset is used; the
/// switches are on only for a literal JSON `true`.
pub fn palette_settings(config: &Config) -> PaletteSettings {
    let mut settings = PaletteSettings::default();
    let Some(palette) = config.value("palette").and_then(Value::as_object) else {
        return settings;
    };
    settings.colors = crate::palette::colors(config);
    let flag = |name: &str| palette.get(name) == Some(&Value::Bool(true));
    settings.dock = flag("dock");
    settings.tray = flag("tray");
    settings.panel = flag("panel");
    settings.discrete = flag("discrete");
    settings.wallpaper = flag("wallpaper");
    settings
}

/// Substitute the wallpaper accent for display only; the manual first
/// swatch survives toggling.
pub fn effective_colors(colors: &[String], follow: bool, accent: Option<&str>) -> Vec<String> {
    crate::palette::effective_colors(colors, follow, accent)
}

/// The effect to preview with, or `None` when the palette is off for
/// this surface (dock or tray).
pub fn effect_for(
    settings: &PaletteSettings,
    in_tray: bool,
    wallpaper_accent: Option<&str>,
) -> Option<PaletteEffect> {
    let enabled = if in_tray {
        settings.tray
    } else {
        settings.dock
    };
    enabled.then(|| PaletteEffect {
        colors: effective_colors(&settings.colors, settings.wallpaper, wallpaper_accent),
        discrete: settings.discrete,
    })
}

/// Python's round-half-to-even, which the Python renderer relies on.
fn python_round(value: f64) -> i64 {
    let floor = value.floor();
    let fraction = value - floor;
    let rounded = if fraction < 0.5 {
        floor
    } else if fraction > 0.5 {
        floor + 1.0
    } else if (floor as i64) % 2 == 0 {
        floor
    } else {
        floor + 1.0
    };
    rounded as i64
}

/// Map an image through the palette, preserving source transparency.
/// Mirrors `palette.colorize`, including the two-colour discrete tweak
/// that keeps a white glyph distinct from bright saturated backgrounds.
pub fn colorize(
    frame: &RgbaImage,
    colors: &[String],
    discrete: bool,
) -> Result<RgbaImage, BoxError> {
    if colors.len() < 2 {
        return Err("Для палитры нужно минимум два цвета".into());
    }
    let inks: Vec<[u8; 3]> = colors
        .iter()
        .map(|color| parse_hex_color(color))
        .collect::<Result<_, _>>()?;
    let mut lut = [[0u8; 3]; 256];
    for (value, entry) in lut.iter_mut().enumerate() {
        let mut t = value as f64 * (inks.len() - 1) as f64 / 255.0;
        if discrete {
            t = (t + 0.5).floor();
        }
        let index = (t as usize).min(inks.len() - 2);
        let fraction = t - index as f64;
        for channel in 0..3 {
            let from = inks[index][channel] as f64;
            let to = inks[index + 1][channel] as f64;
            entry[channel] = python_round(from + (to - from) * fraction).clamp(0, 255) as u8;
        }
    }
    let mut output = RgbaImage::new(frame.width(), frame.height());
    for (x, y, pixel) in frame.enumerate_pixels() {
        let [red, green, blue, alpha] = pixel.0;
        let mut grey = (0.2126 * red as f64 + 0.7152 * green as f64 + 0.0722 * blue as f64) as u32;
        if discrete && inks.len() == 2 {
            let darkest = red.min(green).min(blue) as f64;
            grey = (grey as f64 * 0.6 + darkest * 0.4).round() as u32;
        }
        let [red, green, blue] = lut[grey.min(255) as usize];
        output.put_pixel(x, y, Rgba([red, green, blue, alpha]));
    }
    Ok(output)
}

/// Render the frame onto a transparent square canvas. The original
/// 100% reference is kept: scale 1 fills half the canvas, and zoom past
/// 200% crops around the centre.
pub fn scaled_canvas_side(frame: &RgbaImage, scale: f64, side: u32) -> Result<RgbaImage, BoxError> {
    if side == 0 || frame.width() == 0 || frame.height() == 0 {
        return Err("Пустое изображение".into());
    }
    let target = python_round(side as f64 * BASE as f64 * normalize_scale(scale)? / CANVAS as f64);
    let ratio = target as f64 / frame.width().max(frame.height()) as f64;
    let width = python_round(frame.width() as f64 * ratio).max(1) as u32;
    let height = python_round(frame.height() as f64 * ratio).max(1) as u32;
    let resized;
    let frame = if width == frame.width() && height == frame.height() {
        frame
    } else {
        resized = image::imageops::resize(frame, width, height, FilterType::Lanczos3);
        &resized
    };
    let mut canvas = RgbaImage::new(side, side);
    let offset_x = (side as i64 - width as i64).div_euclid(2);
    let offset_y = (side as i64 - height as i64).div_euclid(2);
    for (x, y, pixel) in frame.enumerate_pixels() {
        let canvas_x = offset_x + x as i64;
        let canvas_y = offset_y + y as i64;
        if canvas_x >= 0 && canvas_y >= 0 && canvas_x < side as i64 && canvas_y < side as i64 {
            canvas.put_pixel(canvas_x as u32, canvas_y as u32, *pixel);
        }
    }
    Ok(canvas)
}

pub fn scaled_canvas(frame: &RgbaImage, scale: f64) -> Result<RgbaImage, BoxError> {
    scaled_canvas_side(frame, scale, CANVAS)
}

fn encode_png(frame: &RgbaImage) -> Result<Vec<u8>, BoxError> {
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes).write_image(
        frame.as_raw(),
        frame.width(),
        frame.height(),
        ExtendedColorType::Rgba8,
    )?;
    Ok(bytes)
}

/// The exported PNG: scaled canvas, then the palette effect if any.
pub fn render_png(
    frame: &RgbaImage,
    scale: f64,
    effect: Option<&PaletteEffect>,
) -> Result<Vec<u8>, BoxError> {
    let canvas = scaled_canvas(frame, scale)?;
    let canvas = match effect {
        Some(effect) => colorize(&canvas, &effect.colors, effect.discrete)?,
        None => canvas,
    };
    encode_png(&canvas)
}

/// Export the PNG atomically to `dest`.
pub fn export_png(
    dest: &Path,
    frame: &RgbaImage,
    scale: f64,
    effect: Option<&PaletteEffect>,
) -> Result<(), BoxError> {
    let content = render_png(frame, scale, effect)?;
    publish(dest, &content, 0o644)?;
    Ok(())
}

fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Strict standard base64, matching Python's `b64decode(validate=True)`
/// for the pack artwork stored in `packs.json`.
fn decode_base64(text: &str) -> Result<Vec<u8>, BoxError> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err("Некорректная base64-строка в наборе".into());
    }
    let padding = bytes.iter().rev().take_while(|byte| **byte == b'=').count();
    if padding > 2 {
        return Err("Некорректная base64-строка в наборе".into());
    }
    let mut decoded = Vec::with_capacity(bytes.len() / 4 * 3);
    for (index, chunk) in bytes.chunks(4).enumerate() {
        let last = (index + 1) * 4 == bytes.len();
        let mut values = [0u8; 4];
        for (slot, byte) in chunk.iter().enumerate() {
            if *byte == b'=' {
                if !last || slot < 4 - padding {
                    return Err("Некорректная base64-строка в наборе".into());
                }
            } else {
                values[slot] = base64_value(*byte).ok_or("Некорректная base64-строка в наборе")?;
            }
        }
        let triple = ((values[0] as u32) << 18)
            | ((values[1] as u32) << 12)
            | ((values[2] as u32) << 6)
            | values[3] as u32;
        decoded.push((triple >> 16) as u8);
        if !(last && padding >= 2) {
            decoded.push((triple >> 8) as u8);
        }
        if !(last && padding >= 1) {
            decoded.push(triple as u8);
        }
    }
    Ok(decoded)
}

fn asset_path(data_dir: &Path, content: &[u8], suffix: &str) -> PathBuf {
    let digest = Sha256::digest(content);
    data_dir
        .join("library-assets")
        .join(format!("{digest:x}{suffix}"))
}

/// Materialise one pack entry's artwork as a private local file, the
/// same content-addressed path Python's `library.entry_image` uses.
pub fn entry_image(data_dir: &Path, entry: &Value) -> Result<PathBuf, BoxError> {
    let image = entry
        .get("image")
        .and_then(Value::as_str)
        .ok_or("В записи набора нет изображения")?;
    let raw = decode_base64(image)?;
    let dest = asset_path(data_dir, &raw, ".png");
    publish(&dest, &raw, 0o600)?;
    Ok(dest)
}

fn scale_from_value(value: &Value) -> Result<f64, BoxError> {
    let scale = match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.parse::<f64>().ok(),
        Value::Bool(true) => Some(1.0),
        Value::Bool(false) => Some(0.0),
        _ => None,
    };
    let scale = scale.ok_or("Масштаб должен быть положительным числом")?;
    normalize_scale(scale)
}

/// One copy of each local artwork for exactly this app, without
/// applying an entire pack. Matching is case-insensitive but exact:
/// `fun.dotify.Beta` variants are not offered for `Dotify` or the other
/// way round.
pub fn variants_from_value(
    packs: &Value,
    data_dir: &Path,
    app_id: &str,
) -> Result<Vec<Variant>, BoxError> {
    let packs = packs
        .as_object()
        .ok_or("Повреждён файл сохранённых наборов")?;
    let wanted = casefold(app_id);
    let mut choices = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for (title, pack) in packs {
        let entries = pack
            .get("entries")
            .and_then(Value::as_array)
            .ok_or("Повреждён файл сохранённых наборов")?;
        for entry in entries {
            let entry_app = entry
                .get("app_id")
                .and_then(Value::as_str)
                .ok_or("Повреждён файл сохранённых наборов")?;
            if casefold(entry_app) != wanted {
                continue;
            }
            let path = entry_image(data_dir, entry)?;
            if !seen.insert(path.clone()) {
                continue;
            }
            let scale = match entry.get("scale") {
                Some(value) => scale_from_value(value)?,
                None => normalize_scale(1.0)?,
            };
            choices.push(Variant {
                pack: title.clone(),
                path,
                scale,
            });
        }
    }
    Ok(choices)
}

/// Variants from the saved packs in `data_dir` (`packs.json` there).
/// A missing file simply means no packs yet.
pub fn variants_in(data_dir: &Path, app_id: &str) -> Result<Vec<Variant>, BoxError> {
    let bytes = match fs::read(data_dir.join("packs.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(Box::new(error)),
    };
    let packs: Value = serde_json::from_slice(&bytes)?;
    variants_from_value(&packs, data_dir, app_id)
}

/// Crop transparent borders, as the library normalisation does before
/// an icon is measured or scaled.
pub fn normalize_image(frame: &RgbaImage) -> Result<RgbaImage, BoxError> {
    let mut bounds: Option<(u32, u32, u32, u32)> = None;
    for (x, y, pixel) in frame.enumerate_pixels() {
        if pixel.0[3] == 0 {
            continue;
        }
        bounds = Some(match bounds {
            None => (x, y, x + 1, y + 1),
            Some((left, top, right, bottom)) => {
                (left.min(x), top.min(y), right.max(x + 1), bottom.max(y + 1))
            }
        });
    }
    let (left, top, right, bottom) = bounds.ok_or("Изображение полностью прозрачное")?;
    Ok(image::imageops::crop_imm(frame, left, top, right - left, bottom - top).to_image())
}

/// Store the normalised frame as a private content-addressed PNG and
/// return its path, like Python's `library.normalized`.
pub fn store_normalized(data_dir: &Path, frame: &RgbaImage) -> Result<PathBuf, BoxError> {
    let cropped = normalize_image(frame)?;
    let content = encode_png(&cropped)?;
    let dest = asset_path(data_dir, &content, ".png");
    publish(&dest, &content, 0o600)?;
    Ok(dest)
}

/// Normalise a local image file. URL downloads and theme-icon lookup
/// stay with the core/provider layer; this handles the file itself.
pub fn normalized_file(data_dir: &Path, source: &Path) -> Result<PathBuf, BoxError> {
    let frame = crate::core::decode_file_to_rgba(source)?;
    store_normalized(data_dir, &frame)
}

/// Run a dock `set` and only then ensure the reactive dock layer, the
/// ordering the Python CLI guarantees. A failed set ensures nothing.
pub fn ensure_dock_after<T, E>(
    operation: impl FnOnce() -> Result<T, E>,
    ensure_dock: impl FnOnce(),
) -> Result<T, E> {
    let result = operation()?;
    ensure_dock();
    Ok(result)
}

/// One `iconize list` line.
pub fn format_app_line(app: &StudioApp, custom: Option<&str>) -> String {
    let mut line = format!("{}\t{}\t{}", app.app_id, app.name, app.original_icon);
    if let Some(custom) = custom.filter(|custom| !custom.is_empty()) {
        line.push_str(&format!("\tcustom: {custom}"));
    }
    line
}

/// The palette lines of `iconize doctor`.
pub fn palette_status_lines(
    settings: &PaletteSettings,
    available: impl Fn(&str) -> bool,
) -> Vec<String> {
    [
        ("dock", settings.dock),
        ("tray", settings.tray),
        ("panel", settings.panel),
    ]
    .iter()
    .map(|(target, enabled)| {
        format!(
            "palette {target}: {}{}",
            if *enabled { "on" } else { "off" },
            if available(target) {
                ""
            } else {
                " (unavailable)"
            }
        )
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            loop {
                let counter = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!(
                    "iconize-studio-test-{label}-{}-{counter}",
                    std::process::id()
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        continue;
                    }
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

    fn app(app_id: &str) -> StudioApp {
        StudioApp {
            app_id: app_id.to_owned(),
            name: app_id.replace('.', " "),
            icon: app_id.to_owned(),
            original_icon: app_id.to_owned(),
        }
    }

    fn apps() -> Vec<StudioApp> {
        [
            "A",
            "B",
            "C",
            "Dotify",
            "fun.dotify.Beta",
            "D",
            "E",
            "F",
            "G",
        ]
        .iter()
        .map(|app_id| app(app_id))
        .collect()
    }

    fn ids(group: &[StudioApp]) -> Vec<&str> {
        group.iter().map(|app| app.app_id.as_str()).collect()
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn pins_preserve_order_and_selected_identity() {
        let apps = apps();
        let pins = strings(&["C.desktop", "fun.dotify.beta", "B", "C", "unknown"]);
        let group = neighbours(&apps, &apps[4], None, &pins);
        assert_eq!(ids(&group), ["C", "fun.dotify.Beta", "B"]);
        let group = neighbours(&apps, &apps[0], None, &pins);
        assert_eq!(ids(&group), ["C", "fun.dotify.Beta", "A", "B"]);
    }

    #[test]
    fn manual_selection_and_defaults() {
        let apps = apps();
        let empty: HashSet<String> = HashSet::new();
        assert_eq!(
            neighbours(&apps, &apps[4], Some(&empty), &[]),
            [apps[4].clone()]
        );
        let group = neighbours(&apps, &apps[7], None, &[]);
        assert_eq!(group.len(), 7);
        assert!(group.contains(&apps[7]));
        let chosen: HashSet<String> = strings(&["A", "B"]).into_iter().collect();
        let group = neighbours(&apps, &apps[1], Some(&chosen), &strings(&["C"]));
        assert_eq!(group, apps[..2].to_vec());
    }

    #[test]
    fn reads_pins_safely() {
        for data in [
            "{",
            "[]",
            "{\"dock\":null}",
            "{\"dock\":{\"pinned\":\"zen\"}}",
        ] {
            assert_eq!(parse_pins(data), Vec::<String>::new(), "accepted {data}");
        }
        assert_eq!(
            parse_pins("{\"dock\":{\"pinned\":[\"zen\",null,\"\",\"steam\"]}}"),
            strings(&["zen", "steam"])
        );
        let dir = TempDir::new("pins");
        let path = dir.join("ryoku/shell.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{\"dock\":{\"pinned\":[\"zen\"]}}").unwrap();
        assert_eq!(pins_from(&path), strings(&["zen"]));
        assert_eq!(pins_from(&dir.join("missing.json")), Vec::<String>::new());
    }

    #[test]
    fn filter_by_tokens_or_id() {
        let apps = apps();
        assert!(matches_text(&apps[4].name, &apps[4].app_id, "dotify beta"));
        assert!(matches_text(&apps[4].name, &apps[4].app_id, "FUN.DOTIFY"));
        assert!(!matches_text(&apps[3].name, &apps[3].app_id, "dotify beta"));
        assert!(matches_text(&apps[3].name, &apps[3].app_id, ""));
    }

    #[test]
    fn export_uses_selected_palette_and_zoom_preserving_alpha() {
        let source = RgbaImage::from_pixel(16, 16, Rgba([255, 0, 0, 255]));
        let effect = PaletteEffect {
            colors: strings(&["#000000", "#FFFFFF"]),
            discrete: true,
        };
        let data = render_png(&source, 1.0, Some(&effect)).unwrap();
        let image = image::load_from_memory(&data).unwrap().to_rgba8();
        assert_eq!((image.width(), image.height()), (1024, 1024));
        assert_eq!(image.get_pixel(512, 512).0, [0, 0, 0, 255]);
        assert_eq!(image.get_pixel(1, 1).0[3], 0);
        let data = render_png(&source, 2.0, None).unwrap();
        let image = image::load_from_memory(&data).unwrap().to_rgba8();
        assert_eq!(image.get_pixel(1, 1).0, [255, 0, 0, 255]);
        assert_eq!(source.get_pixel(1, 1).0, [255, 0, 0, 255]);
    }

    #[test]
    fn collection_choices_match_exact_app_and_deduplicate_art() {
        let dir = TempDir::new("variants");
        let packs = json!({
            "Test": {"entries": [
                {"app_id": "Dotify", "image": "c3RhYmxl", "scale": 1},
                {"app_id": "fun.dotify.Beta", "image": "YmV0YQ==", "scale": 1.5},
                {"app_id": "FUN.DOTIFY.BETA", "image": "YmV0YQ==", "scale": 1.5}
            ]}
        });
        fs::write(dir.join("packs.json"), packs.to_string()).unwrap();
        let choices = variants_in(&dir.0, "fun.dotify.Beta").unwrap();
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].pack, "Test");
        assert_eq!(choices[0].scale, 1.5);
        assert_eq!(fs::read(&choices[0].path).unwrap(), b"beta");
        let mode = fs::metadata(&choices[0].path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o600);
        assert!(variants_in(&dir.join("absent"), "fun.dotify.Beta")
            .unwrap()
            .is_empty());
    }

    fn write_packs(dir: &TempDir, packs: Value) {
        fs::write(dir.join("packs.json"), packs.to_string()).unwrap();
    }

    fn packs_with_entries(entries: Value) -> Value {
        json!({"Test": {"entries": entries}})
    }

    #[test]
    fn variants_reject_invalid_matching_entries() {
        // Python's variants() propagates these failures instead of
        // skipping the entry. entry_image runs before scale validation,
        // so a bad scale still materialises the artwork first.
        let cases: Vec<(&str, Value, &str, bool)> = vec![
            (
                "invalid base64 characters",
                json!({"app_id": "Dotify", "image": "***=", "scale": 1}),
                "Некорректная base64-строка в наборе",
                false,
            ),
            (
                "invalid base64 padding",
                json!({"app_id": "Dotify", "image": "YmV0YQ", "scale": 1}),
                "Некорректная base64-строка в наборе",
                false,
            ),
            (
                "missing image",
                json!({"app_id": "Dotify", "scale": 1}),
                "В записи набора нет изображения",
                false,
            ),
            (
                "null image",
                json!({"app_id": "Dotify", "image": null, "scale": 1}),
                "В записи набора нет изображения",
                false,
            ),
            (
                "numeric image",
                json!({"app_id": "Dotify", "image": 42, "scale": 1}),
                "В записи набора нет изображения",
                false,
            ),
            (
                "zero scale",
                json!({"app_id": "Dotify", "image": "YmV0YQ==", "scale": 0}),
                "Масштаб должен быть положительным числом",
                true,
            ),
            (
                "negative scale",
                json!({"app_id": "Dotify", "image": "YmV0YQ==", "scale": -2}),
                "Масштаб должен быть положительным числом",
                true,
            ),
            (
                "non-numeric scale",
                json!({"app_id": "Dotify", "image": "YmV0YQ==", "scale": "wide"}),
                "Масштаб должен быть положительным числом",
                true,
            ),
            (
                "null scale",
                json!({"app_id": "Dotify", "image": "YmV0YQ==", "scale": null}),
                "Масштаб должен быть положительным числом",
                true,
            ),
            (
                "false scale",
                json!({"app_id": "Dotify", "image": "YmV0YQ==", "scale": false}),
                "Масштаб должен быть положительным числом",
                true,
            ),
            (
                "NaN scale",
                json!({"app_id": "Dotify", "image": "YmV0YQ==", "scale": "NaN"}),
                "Масштаб должен быть положительным числом",
                true,
            ),
            (
                "infinite scale",
                json!({"app_id": "Dotify", "image": "YmV0YQ==", "scale": "inf"}),
                "Масштаб должен быть положительным числом",
                true,
            ),
        ];
        for (label, entry, message, materialised) in cases {
            let dir = TempDir::new("variants-invalid");
            write_packs(&dir, packs_with_entries(json!([entry])));
            let error = variants_in(&dir.0, "Dotify").unwrap_err();
            assert_eq!(error.to_string(), message, "{label}");
            assert_eq!(dir.join("library-assets").exists(), materialised, "{label}");
        }

        // Out-of-range positive scales are clamped by normalize_scale,
        // exactly as in Python; a missing scale defaults to 1.
        let valid: Vec<(&str, Value, f64)> = vec![
            (
                "missing scale",
                json!({"app_id": "Dotify", "image": "YmV0YQ=="}),
                1.0,
            ),
            (
                "below minimum",
                json!({"app_id": "Dotify", "image": "YmV0YQ==", "scale": 0.1}),
                0.5,
            ),
            (
                "above maximum",
                json!({"app_id": "Dotify", "image": "YmV0YQ==", "scale": 99}),
                3.0,
            ),
            (
                "string scale",
                json!({"app_id": "Dotify", "image": "YmV0YQ==", "scale": "1.25"}),
                1.25,
            ),
            (
                "true scale",
                json!({"app_id": "Dotify", "image": "YmV0YQ==", "scale": true}),
                1.0,
            ),
        ];
        for (label, entry, scale) in valid {
            let dir = TempDir::new("variants-scale");
            write_packs(&dir, packs_with_entries(json!([entry])));
            let choices = variants_in(&dir.0, "Dotify").unwrap();
            assert_eq!(choices.len(), 1, "{label}");
            assert_eq!(choices[0].scale, scale, "{label}");
        }
    }

    #[test]
    fn variants_ignore_other_apps_and_materialise_non_png_artwork() {
        let dir = TempDir::new("variants-non-png");
        write_packs(
            &dir,
            packs_with_entries(json!([
                {"app_id": "Other", "image": "***=", "scale": "wide"},
                {"app_id": "Another", "scale": 0},
                {"app_id": "Dotify", "image": "bm90IGEgcG5n", "scale": 1}
            ])),
        );
        // Like Python's library.entry_image, variants() does not validate
        // that the decoded bytes really are a PNG; it materialises them
        // verbatim under a .png name and leaves decoding to apply time.
        let choices = variants_in(&dir.0, "Dotify").unwrap();
        assert_eq!(choices.len(), 1);
        assert_eq!(fs::read(&choices[0].path).unwrap(), b"not a png");
        assert_eq!(
            choices[0].path.extension().and_then(|ext| ext.to_str()),
            Some("png")
        );

        // A broken matching entry fails the whole call rather than
        // returning the valid choices collected before it.
        write_packs(
            &dir,
            packs_with_entries(json!([
                {"app_id": "Dotify", "image": "YmV0YQ==", "scale": 1},
                {"app_id": "dotify", "image": "***=", "scale": 1}
            ])),
        );
        let error = variants_in(&dir.0, "Dotify").unwrap_err();
        assert_eq!(error.to_string(), "Некорректная base64-строка в наборе");

        // Structural damage is an error even before app matching.
        write_packs(&dir, packs_with_entries(json!([{"image": "***="}])));
        let error = variants_in(&dir.0, "Dotify").unwrap_err();
        assert_eq!(error.to_string(), "Повреждён файл сохранённых наборов");
        write_packs(&dir, json!({"Broken": {}}));
        let error = variants_in(&dir.0, "Dotify").unwrap_err();
        assert_eq!(error.to_string(), "Повреждён файл сохранённых наборов");
    }

    #[test]
    fn variants_deduplicate_case_variants_and_images_deterministically() {
        let dir = TempDir::new("variants-dedup");
        // serde_json without preserve_order iterates packs by sorted
        // title, so Alpha wins the shared artwork even though Zeta is
        // written first; entries keep their in-pack order. The duplicate
        // in Zeta is skipped before its broken scale is ever parsed.
        write_packs(
            &dir,
            json!({
                "Zeta": {"entries": [
                    {"app_id": "FUN.DOTIFY.BETA", "image": "c2hhcmVk", "scale": 0.75},
                    {"app_id": "fun.dotify.beta", "image": "emV0YQ==", "scale": 1.25},
                    {"app_id": "fun.dotify.Beta", "image": "c2hhcmVk", "scale": "wide"}
                ]},
                "Alpha": {"entries": [
                    {"app_id": "Fun.Dotify.Beta", "image": "c2hhcmVk", "scale": 2},
                    {"app_id": "fun.dotify.Beta", "image": "YWxwaGE=", "scale": 1.5}
                ]}
            }),
        );
        let choices = variants_in(&dir.0, "fun.dotify.Beta").unwrap();
        let summary: Vec<(&str, f64, Vec<u8>)> = choices
            .iter()
            .map(|choice| {
                (
                    choice.pack.as_str(),
                    choice.scale,
                    fs::read(&choice.path).unwrap(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("Alpha", 2.0, b"shared".to_vec()),
                ("Alpha", 1.5, b"alpha".to_vec()),
                ("Zeta", 1.25, b"zeta".to_vec()),
            ]
        );
        assert_eq!(variants_in(&dir.0, "FUN.DOTIFY.BETA").unwrap(), choices);
    }

    #[test]
    fn normalized_file_crops_borders_and_rejects_fully_transparent_png() {
        let dir = TempDir::new("normalized-file");
        let mut frame = RgbaImage::new(5, 4);
        frame.put_pixel(1, 1, Rgba([255, 0, 0, 255]));
        frame.put_pixel(3, 2, Rgba([0, 255, 0, 128]));
        let source = dir.join("source.png");
        fs::write(&source, encode_png(&frame).unwrap()).unwrap();
        let path = normalized_file(&dir.0, &source).unwrap();
        assert!(path.starts_with(dir.join("library-assets")));
        let stored = image::open(&path).unwrap().to_rgba8();
        assert_eq!((stored.width(), stored.height()), (3, 2));
        assert_eq!(stored.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(stored.get_pixel(2, 1).0, [0, 255, 0, 128]);
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o600);

        // A fully transparent PNG is a clear error, and no empty asset
        // is left behind in the data directory.
        let empty_dir = TempDir::new("normalized-transparent");
        let transparent = dir.join("transparent.png");
        let frame = RgbaImage::from_pixel(4, 4, Rgba([255, 0, 0, 0]));
        fs::write(&transparent, encode_png(&frame).unwrap()).unwrap();
        let error = normalized_file(&empty_dir.0, &transparent).unwrap_err();
        assert_eq!(error.to_string(), "Изображение полностью прозрачное");
        assert!(!empty_dir.join("library-assets").exists());
    }

    #[test]
    fn palette_settings_fall_back_and_effect_follows_surface() {
        let mut config = Config::default();
        config.set_value(
            "palette",
            json!({"colors": ["red"], "dock": true, "tray": "yes", "discrete": true}),
        );
        let settings = palette_settings(&config);
        assert_eq!(settings.colors, strings(&["#000000", "#FFFFFF"]));
        assert!(settings.dock);
        assert!(!settings.tray);
        assert!(effect_for(&settings, false, None).is_some());
        assert!(effect_for(&settings, true, None).is_none());
        assert_eq!(
            effective_colors(&settings.colors, true, Some("#123456")),
            strings(&["#123456", "#FFFFFF"])
        );
    }

    #[test]
    fn palette_colors_are_validated_one_by_one() {
        let settings_for = |palette: Value| {
            let mut config = Config::default();
            config.set_value("palette", palette);
            palette_settings(&config)
        };

        // A broken swatch is dropped; the valid ones survive in order.
        let settings = settings_for(json!({"colors": ["#000000", "bad", "#FFFFFF"]}));
        assert_eq!(settings.colors, strings(&["#000000", "#FFFFFF"]));

        // A lone survivor is padded with a contrasting default.
        let settings = settings_for(json!({"colors": ["bad", "#123456"]}));
        assert_eq!(settings.colors, strings(&["#123456", "#FFFFFF"]));
        let settings = settings_for(json!({"colors": ["#FFFFFF"]}));
        assert_eq!(settings.colors, strings(&["#FFFFFF", "#000000"]));

        // Black-and-white only when no valid colour remains.
        let settings = settings_for(json!({"colors": ["bad", 42, null, "#12345", ""]}));
        assert_eq!(settings.colors, strings(&["#000000", "#FFFFFF"]));

        // More than five valid colours are truncated to the first five.
        let settings = settings_for(json!({"colors": [
            "#000001", "#000002", "#000003", "#000004", "#000005", "#000006", "#000007"
        ]}));
        assert_eq!(
            settings.colors,
            strings(&["#000001", "#000002", "#000003", "#000004", "#000005"])
        );
    }

    #[test]
    fn palette_targets_require_literal_json_true() {
        let mut config = Config::default();
        config.set_value(
            "palette",
            json!({
                "colors": ["#112233", "#FFFFFF"],
                "dock": 1,
                "tray": "true",
                "panel": 1,
                "discrete": "true",
                "wallpaper": 1
            }),
        );
        let settings = palette_settings(&config);
        assert!(!settings.dock);
        assert!(!settings.tray);
        assert!(!settings.panel);
        assert!(!settings.discrete);
        assert!(!settings.wallpaper);
        assert!(effect_for(&settings, false, None).is_none());
        assert!(effect_for(&settings, true, None).is_none());
    }

    #[test]
    fn wallpaper_accent_replaces_only_first_effective_color() {
        let mut config = Config::default();
        config.set_value(
            "palette",
            json!({
                "colors": ["#112233", "#445566", "#778899"],
                "dock": true,
                "wallpaper": true
            }),
        );
        let settings = palette_settings(&config);
        let effect = effect_for(&settings, false, Some("#aabbcc")).unwrap();
        assert_eq!(effect.colors, strings(&["#AABBCC", "#445566", "#778899"]));
        // The manual first swatch in the settings and the config is untouched.
        assert_eq!(settings.colors, strings(&["#112233", "#445566", "#778899"]));
        assert_eq!(palette_settings(&config).colors, settings.colors);
        // A broken or empty accent, or following switched off, changes nothing.
        assert_eq!(
            effective_colors(&settings.colors, true, Some("bad")),
            settings.colors
        );
        assert_eq!(
            effective_colors(&settings.colors, true, Some("")),
            settings.colors
        );
        assert_eq!(
            effective_colors(&settings.colors, false, Some("#AABBCC")),
            settings.colors
        );
    }

    #[test]
    fn normalization_crops_transparency_and_stores_private_png() {
        let mut frame = RgbaImage::new(4, 3);
        frame.put_pixel(1, 1, Rgba([255, 0, 0, 255]));
        frame.put_pixel(2, 2, Rgba([0, 255, 0, 128]));
        let cropped = normalize_image(&frame).unwrap();
        assert_eq!((cropped.width(), cropped.height()), (2, 2));
        assert!(normalize_image(&RgbaImage::new(2, 2)).is_err());
        let dir = TempDir::new("normalized");
        let path = store_normalized(&dir.0, &frame).unwrap();
        assert!(path.starts_with(dir.join("library-assets")));
        let stored = image::open(&path).unwrap().to_rgba8();
        assert_eq!((stored.width(), stored.height()), (2, 2));
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn dock_layer_is_ensured_only_after_a_successful_set() {
        let ensured = Cell::new(0);
        let result: Result<(), &str> =
            ensure_dock_after(|| Ok(()), || ensured.set(ensured.get() + 1));
        assert!(result.is_ok());
        assert_eq!(ensured.get(), 1);
        let result: Result<(), &str> =
            ensure_dock_after(|| Err("nope"), || ensured.set(ensured.get() + 1));
        assert!(result.is_err());
        assert_eq!(ensured.get(), 1);
    }

    #[test]
    fn base64_is_strict() {
        assert_eq!(decode_base64("YmV0YQ==").unwrap(), b"beta");
        assert!(decode_base64("YmV0YQ").is_err());
        assert!(decode_base64("***=").is_err());
        assert!(decode_base64("Y=Q=").is_err());
    }
}
