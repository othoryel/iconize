//! GTK4 interface for Iconize.
//!
//! Plain GTK4 widgets are used instead of libadwaita: the Rust crate does
//! not depend on it. Heavy work (desktop/tray scans, downloads, image
//! decoding and every config mutation) runs through `gio::spawn_blocking`
//! and returns to the main thread through a local future.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use gtk4 as gtk;
use image::RgbaImage;

use crate::config::{BoxError, Config};
use crate::core::{self, DesktopApp, Paths};
use crate::{library, palette, studio, tray};

const PREVIEW_SIZE: i32 = 160;
type Shared = Rc<Ui>;

fn spawn<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + 'static,
) {
    let handle = gio::spawn_blocking(work);
    glib::MainContext::default().spawn_local(async move {
        if let Ok(value) = handle.await {
            done(value);
        }
    });
}

fn err<T>(result: Result<T, BoxError>) -> Result<T, String> {
    result.map_err(|error| error.to_string())
}

/// Run a config mutation as one recorded history transition. The core
/// history hook owns the single entry for the whole operation, including
/// a batch over many apps; recording here as well would double it.
fn with_history<T>(
    paths: &Paths,
    operation: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    match core::with_recorded_history(paths, operation) {
        Ok(outcome) => outcome,
        Err(error) => Err(error.to_string()),
    }
}

fn is_url(value: &str) -> bool {
    value.starts_with("http://") || value.starts_with("https://")
}

fn expand_home(value: &str) -> String {
    if let Some(rest) = value.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return format!("{home}/{rest}");
        }
    }
    value.to_owned()
}

fn shorten_home(value: &str) -> String {
    if let Ok(home) = std::env::var("HOME") {
        if let Some(rest) = value.strip_prefix(&format!("{home}/")) {
            return format!("~/{rest}");
        }
    }
    value.to_owned()
}

fn same_icon_value(value: &str, path: &str) -> bool {
    let value = value.trim();
    expand_home(value) == path || value == shorten_home(path)
}

fn sanitize(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-').to_owned();
    if cleaned.is_empty() {
        "icon".to_owned()
    } else {
        cleaned
    }
}

fn scope_value<'a>(
    config: &'a Config,
    in_tray: bool,
    section: &str,
    app_id: &str,
) -> Option<&'a serde_json::Value> {
    let map = if in_tray {
        config.value("trayIcons")?.get(section)?.as_object()?
    } else {
        config.section(section)?
    };
    map.get(app_id).or_else(|| {
        map.iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(app_id))
            .map(|(_, value)| value)
    })
}

fn scope_string(config: &Config, in_tray: bool, section: &str, app_id: &str) -> Option<String> {
    scope_value(config, in_tray, section, app_id)
        .and_then(|value| value.as_str())
        .map(str::to_owned)
        .filter(|value| !value.trim().is_empty())
}

fn scope_scale(config: &Config, in_tray: bool, app_id: &str) -> f64 {
    scope_value(config, in_tray, "scales", app_id)
        .and_then(|value| value.as_f64())
        .filter(|value| value.is_finite())
        .unwrap_or(1.0)
        .clamp(core::MIN_SCALE, core::MAX_SCALE)
}

fn source_value(config: &Config, in_tray: bool, app_id: &str) -> Option<String> {
    scope_string(config, in_tray, "sources", app_id)
        .or_else(|| scope_string(config, in_tray, "overrides", app_id))
}

fn make_label(text: &str, classes: &[&str]) -> gtk::Label {
    let label = gtk::Label::builder().label(text).xalign(0.0).build();
    for class in classes {
        label.add_css_class(class);
    }
    label
}

fn ellipsized_label(text: &str, classes: &[&str], max_chars: i32) -> gtk::Label {
    let label = make_label(text, classes);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.set_max_width_chars(max_chars);
    label
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .build()
}

fn texture(frame: &RgbaImage) -> gdk::MemoryTexture {
    gdk::MemoryTexture::new(
        frame.width() as i32,
        frame.height() as i32,
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(frame.as_raw().to_vec()),
        (frame.width() * 4) as usize,
    )
}

fn show_frame(image: &gtk::Image, frame: &RgbaImage, effect: Option<&studio::PaletteEffect>) {
    let shown = match effect {
        Some(effect) => studio::colorize(frame, &effect.colors, effect.discrete)
            .unwrap_or_else(|_| frame.clone()),
        None => frame.clone(),
    };
    image.set_paintable(Some(&texture(&shown)));
}

fn theme_has_icon(name: &str) -> bool {
    gdk::Display::default()
        .map(|display| gtk::IconTheme::for_display(&display).has_icon(name))
        .unwrap_or(false)
}

fn theme_file(name: &str, size: i32) -> Option<PathBuf> {
    let display = gdk::Display::default()?;
    let theme = gtk::IconTheme::for_display(&display);
    if !theme.has_icon(name) {
        return None;
    }
    theme
        .lookup_icon(
            name,
            &[] as &[&str],
            size,
            1,
            gtk::TextDirection::Ltr,
            gtk::IconLookupFlags::empty(),
        )
        .file()
        .and_then(|file| file.path())
}

fn frame_from_pixbuf(path: &Path, size: i32) -> Option<RgbaImage> {
    let pixbuf = gdk_pixbuf::Pixbuf::from_file_at_size(path, size, size).ok()?;
    let bytes = pixbuf.save_to_bufferv("png", &[]).ok()?;
    image::load_from_memory(&bytes)
        .ok()
        .map(|img| img.to_rgba8())
}

fn sample_frame(value: &str, size: i32) -> Option<RgbaImage> {
    let path = if value.contains('/') {
        PathBuf::from(expand_home(value))
    } else {
        theme_file(value, size * 2)?
    };
    frame_from_pixbuf(&path, size * 2)
}

fn show_icon(image: &gtk::Image, value: &str, effect: Option<&studio::PaletteEffect>) {
    if effect.is_some() && !value.is_empty() {
        if let Some(frame) = sample_frame(value, image.pixel_size()) {
            show_frame(image, &frame, effect);
            return;
        }
    }
    let expanded = expand_home(value);
    if value.contains('/') && Path::new(&expanded).is_file() {
        image.set_from_file(Some(Path::new(&expanded)));
    } else if !value.is_empty() && !value.contains('/') {
        image.set_icon_name(Some(value));
    } else {
        image.set_icon_name(Some("image-missing-symbolic"));
    }
}

fn icon_image(value: &str, size: i32, effect: Option<&studio::PaletteEffect>) -> gtk::Image {
    let image = gtk::Image::builder().pixel_size(size).build();
    show_icon(&image, value, effect);
    image
}

fn load_frame(path: &Path) -> Result<(RgbaImage, u32, u32), String> {
    let frame = image::open(path)
        .map_err(|error| error.to_string())?
        .to_rgba8();
    let (width, height) = (frame.width(), frame.height());
    let frame = if width.max(height) > 960 {
        image::imageops::thumbnail(&frame, 960, 960)
    } else {
        frame
    };
    Ok((frame, width, height))
}

fn confirm(
    parent: &gtk::Window,
    title: &str,
    body: &str,
    action: &str,
    on_confirm: impl FnOnce() + 'static,
) {
    let window = gtk::Window::builder()
        .title(title)
        .transient_for(parent)
        .modal(true)
        .destroy_with_parent(true)
        .default_width(380)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 14);
    content.set_margin_top(20);
    content.set_margin_bottom(20);
    content.set_margin_start(20);
    content.set_margin_end(20);
    let heading = make_label(title, &["title-3"]);
    content.append(&heading);
    let text = make_label(body, &["dim-label"]);
    text.set_wrap(true);
    content.append(&text);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Отмена");
    let accept = gtk::Button::with_label(action);
    accept.add_css_class("destructive-action");
    buttons.append(&cancel);
    buttons.append(&accept);
    content.append(&buttons);
    window.set_child(Some(&content));
    let weak = window.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(window) = weak.upgrade() {
            window.close();
        }
    });
    let callback = Rc::new(RefCell::new(Some(on_confirm)));
    let weak = window.downgrade();
    accept.connect_clicked(move |_| {
        if let Some(window) = weak.upgrade() {
            window.close();
        }
        if let Some(callback) = callback.borrow_mut().take() {
            callback();
        }
    });
    window.present();
}

fn choose_file(
    parent: &gtk::Window,
    title: &str,
    save: bool,
    initial_name: Option<&str>,
    callback: impl FnOnce(PathBuf) + 'static,
) {
    let action = if save {
        gtk::FileChooserAction::Save
    } else {
        gtk::FileChooserAction::Open
    };
    let dialog = gtk::FileChooserNative::new(
        Some(title),
        Some(parent),
        action,
        Some(if save {
            "Сохранить"
        } else {
            "Открыть"
        }),
        Some("Отмена"),
    );
    if let Some(name) = initial_name {
        dialog.set_current_name(name);
    }
    let holder = Rc::new(RefCell::new(Some(dialog.clone())));
    let callback = Rc::new(RefCell::new(Some(callback)));
    dialog.connect_response(move |dialog, response| {
        let _ = holder.borrow_mut().take();
        if response == gtk::ResponseType::Accept {
            if let Some(path) = dialog.file().and_then(|file| file.path()) {
                if let Some(callback) = callback.borrow_mut().take() {
                    callback(path);
                }
            }
        }
    });
    dialog.show();
}

const CSS: &str = r#"
window.studio { background: @window_bg_color; }
.sidebar { background: alpha(@window_fg_color, 0.045); border-right: 1px solid @borders; }
.brand-mark { border-radius: 8px; background: alpha(@accent_bg_color, 0.18); padding: 4px; }
.studio-title { font-size: 22px; font-weight: 700; }
.mono { font-family: monospace; font-size: 12px; }
.caption { font-size: 12px; }
.app-row { border-radius: 14px; margin: 2px 6px; }
.app-name { font-weight: 600; }
.app-caption { font-size: 12px; opacity: 0.62; }
.custom-badge { border-radius: 8px; padding: 2px 7px; font-size: 11px; font-weight: 700; background: alpha(@accent_bg_color, 0.18); color: @accent_color; }
.warn-badge { border-radius: 8px; padding: 2px 7px; font-size: 11px; font-weight: 700; background: alpha(@warning_bg_color, 0.22); color: @warning_color; }
.status-pill { border-radius: 14px; padding: 8px 10px; background: alpha(@window_fg_color, 0.06); }
.canvas { border-radius: 14px; border: 1px solid @borders; }
.canvas-dark { background: #202027; color: #f4f4f6; }
.canvas-light { background: #f2f2f5; color: #202027; }
.dock-preview { border-radius: 14px; padding: 8px 12px; }
.dock-dark { background: alpha(black, 0.34); }
.dock-light { background: alpha(white, 0.72); }
.sample-title { font-size: 12px; font-weight: 700; opacity: 0.72; }
.preview-arrow { opacity: 0.45; }
.scale-value { font-weight: 700; }
.studio-tabs button, .chip { border-radius: 999px; }
.studio-source { border-radius: 14px; padding: 12px; background: alpha(@window_fg_color, 0.045); }
.icon-card { border-radius: 14px; padding: 10px; }
.icon-card.picked { outline: 2px solid @accent_bg_color; outline-offset: -2px; }
.mini-tile { border-radius: 14px; padding: 8px; background: alpha(@window_fg_color, 0.055); }
.provider-badge { border-radius: 8px; padding: 2px 7px; font-size: 11px; background: alpha(@window_fg_color, 0.08); }
.library-card { border-radius: 14px; padding: 12px; background: alpha(@window_fg_color, 0.045); border: 1px solid @borders; }
.active-sample { border-radius: 14px; outline: 2px solid @accent_bg_color; outline-offset: 2px; }
.toast { border-radius: 999px; padding: 9px 16px; background: alpha(black, 0.82); color: white; font-weight: 600; }
.error-label { color: @error_color; }
.success { color: @success_color; }
.warning { color: @warning_color; }
"#;

#[derive(Clone, Debug)]
struct GuiApp {
    app_id: String,
    name: String,
    icon: String,
    capability: String,
    custom: Option<String>,
}

impl GuiApp {
    fn display_icon(&self) -> String {
        self.custom.clone().unwrap_or_else(|| self.icon.clone())
    }
}

#[derive(Clone)]
struct OnlineHit {
    path: String,
    title: String,
    source: String,
    author: String,
}

struct Inner {
    paths: Paths,
    tray_mode: bool,
    online_hit: Option<OnlineHit>,
    all_apps: Vec<GuiApp>,
    visible_apps: Vec<GuiApp>,
    desktop_apps: Vec<DesktopApp>,
    selected_id: Option<String>,
    query: String,
    custom_only: bool,
    valid: bool,
    applying: bool,
    loading_editor: bool,
    refreshing: bool,
    source_frame: Option<Rc<RgbaImage>>,
    current_icon: String,
    dock_source: Option<(String, f64)>,
    effect: Option<studio::PaletteEffect>,
    palette_colors: Vec<String>,
    accent: Option<String>,
    pins: Vec<String>,
    tray_backend: Option<String>,
    tray_supported: bool,
    tray_status: String,
    dark: bool,
    neighbour_choice: Option<std::collections::HashSet<String>>,
    preview_gen: u64,
    refresh_gen: u64,
    search_gen: u64,
    toast_gen: u64,
}

impl Inner {
    fn selected(&self) -> Option<GuiApp> {
        let id = self.selected_id.as_ref()?;
        self.all_apps
            .iter()
            .find(|app| app.app_id.eq_ignore_ascii_case(id))
            .cloned()
    }

    fn editable(&self, app: &GuiApp) -> bool {
        !(self.tray_mode
            && self.tray_backend.as_deref() == Some("sni")
            && !app.capability.is_empty()
            && app.capability != "replaceable")
    }
}

struct RefreshData {
    all_apps: Vec<GuiApp>,
    desktop_apps: Vec<DesktopApp>,
    effect: Option<studio::PaletteEffect>,
    colors: Vec<String>,
    accent: Option<String>,
    pins: Vec<String>,
    status: tray::TrayStatus,
}

struct Ui {
    window: gtk::ApplicationWindow,
    sidebar: gtk::Box,
    dock_tab: gtk::ToggleButton,
    tray_tab: gtk::ToggleButton,
    menu_btn: gtk::MenuButton,
    search: gtk::SearchEntry,
    heading: gtk::Label,
    count_label: gtk::Label,
    custom_only: gtk::ToggleButton,
    listbox: gtk::ListBox,
    tray_icon: gtk::Image,
    tray_label: gtk::Label,
    repair_btn: gtk::Button,
    stack: gtk::Stack,
    placeholder_title: gtk::Label,
    placeholder_desc: gtk::Label,
    name_label: gtk::Label,
    id_label: gtk::Label,
    export_btn: gtk::Button,
    reset_btn: gtk::Button,
    current_image: gtk::Image,
    hero_image: gtk::Image,
    neighbour_box: gtk::Box,
    canvas: gtk::Overlay,
    dots: gtk::DrawingArea,
    scale: gtk::Scale,
    scale_label: gtk::Label,
    default_size: gtk::Button,
    normalize_btn: gtk::Button,
    borrow_btn: gtk::Button,
    favorite_btn: gtk::Button,
    icon_entry: gtk::Entry,
    choose_btn: gtk::Button,
    status_label: gtk::Label,
    apply_btn: gtk::Button,
    action_bar: gtk::Box,
    dock_dark: gtk::ToggleButton,
    toast_label: gtk::Label,
    inner: RefCell<Inner>,
    monitors: RefCell<Vec<gio::FileMonitor>>,
}

impl Ui {
    fn new(app: &gtk::Application, paths: Paths) -> Shared {
        if let Some(display) = gdk::Display::default() {
            let provider = gtk::CssProvider::new();
            provider.load_from_data(CSS);
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("Iconize")
            .default_width(1120)
            .default_height(820)
            .build();
        window.add_css_class("studio");
        window.set_size_request(520, 460);

        let header = gtk::HeaderBar::new();
        let sidebar_toggle = gtk::ToggleButton::builder()
            .icon_name("sidebar-show-symbolic")
            .tooltip_text("Список приложений")
            .active(true)
            .build();
        header.pack_start(&sidebar_toggle);
        let brand = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let brand_mark = gtk::Image::builder()
            .icon_name("io.github.othori.iconize")
            .pixel_size(24)
            .build();
        brand_mark.add_css_class("brand-mark");
        brand.append(&brand_mark);
        brand.append(&make_label("Iconize", &["heading"]));
        header.pack_start(&brand);
        let tabs = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        tabs.add_css_class("studio-tabs");
        let dock_tab = gtk::ToggleButton::builder()
            .label("Док")
            .icon_name("view-grid-symbolic")
            .tooltip_text("Док · Ctrl+1")
            .active(true)
            .build();
        let tray_tab = gtk::ToggleButton::builder()
            .label("Трей")
            .icon_name("view-more-horizontal-symbolic")
            .tooltip_text("Трей · Ctrl+2")
            .build();
        tray_tab.set_group(Some(&dock_tab));
        tabs.append(&dock_tab);
        tabs.append(&tray_tab);
        header.set_title_widget(Some(&tabs));
        let menu_btn = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text("Действия")
            .build();
        header.pack_end(&menu_btn);
        window.set_titlebar(Some(&header));

        let sidebar = gtk::Box::new(gtk::Orientation::Vertical, 10);
        sidebar.add_css_class("sidebar");
        sidebar.set_size_request(300, -1);
        sidebar.set_margin_top(12);
        sidebar.set_margin_bottom(12);
        sidebar.set_margin_start(12);
        sidebar.set_margin_end(12);
        let search = gtk::SearchEntry::builder()
            .placeholder_text("Найти приложение")
            .hexpand(true)
            .build();
        sidebar.append(&search);
        let heading_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let heading = make_label("Приложения", &["heading"]);
        heading.set_hexpand(true);
        let count_label = make_label("0", &["dim-label"]);
        let custom_only = gtk::ToggleButton::builder()
            .icon_name("view-filter-symbolic")
            .tooltip_text("Только свои")
            .build();
        heading_row.append(&heading);
        heading_row.append(&count_label);
        heading_row.append(&custom_only);
        sidebar.append(&heading_row);
        let listbox = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .activate_on_single_click(true)
            .build();
        listbox.add_css_class("navigation-sidebar");
        let list_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .vexpand(true)
            .build();
        list_scroll.set_child(Some(&listbox));
        sidebar.append(&list_scroll);
        let tray_pill = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        tray_pill.add_css_class("status-pill");
        let tray_icon = gtk::Image::builder()
            .icon_name("dialog-warning-symbolic")
            .pixel_size(18)
            .build();
        let tray_label = ellipsized_label("Трей недоступен", &["caption"], 24);
        tray_label.set_hexpand(true);
        tray_label.set_valign(gtk::Align::Center);
        let repair_btn = icon_button("view-refresh-symbolic", "Починить интеграцию трея");
        repair_btn.add_css_class("flat");
        tray_pill.append(&tray_icon);
        tray_pill.append(&tray_label);
        tray_pill.append(&repair_btn);
        sidebar.append(&tray_pill);

        let placeholder = gtk::Box::new(gtk::Orientation::Vertical, 12);
        placeholder.set_valign(gtk::Align::Center);
        placeholder.set_halign(gtk::Align::Center);
        placeholder.set_margin_top(48);
        placeholder.set_margin_bottom(48);
        placeholder.set_margin_start(32);
        placeholder.set_margin_end(32);
        let placeholder_icon = gtk::Image::builder()
            .icon_name("image-x-generic-symbolic")
            .pixel_size(64)
            .halign(gtk::Align::Center)
            .build();
        let placeholder_title = make_label("Приложения", &["title-2"]);
        placeholder_title.set_xalign(0.5);
        let placeholder_desc = make_label("Ничего не найдено", &["dim-label"]);
        placeholder_desc.set_xalign(0.5);
        placeholder_desc.set_wrap(true);
        placeholder.append(&placeholder_icon);
        placeholder.append(&placeholder_title);
        placeholder.append(&placeholder_desc);

        let editor = gtk::Box::new(gtk::Orientation::Vertical, 16);
        editor.set_margin_top(24);
        editor.set_margin_bottom(24);
        editor.set_margin_start(24);
        editor.set_margin_end(24);
        let heading_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let title_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        title_box.set_hexpand(true);
        let name_label = ellipsized_label("", &["studio-title"], 36);
        let id_label = ellipsized_label("", &["dim-label", "caption", "mono"], 44);
        title_box.append(&name_label);
        title_box.append(&id_label);
        let export_btn = icon_button(
            "document-save-as-symbolic",
            "Экспортировать результат в PNG · Ctrl+S",
        );
        let reset_btn = icon_button("edit-undo-symbolic", "Вернуть исходную иконку");
        heading_box.append(&title_box);
        heading_box.append(&export_btn);
        heading_box.append(&reset_btn);
        editor.append(&heading_box);

        let canvas = gtk::Overlay::new();
        canvas.add_css_class("canvas");
        canvas.add_css_class("canvas-dark");
        canvas.set_overflow(gtk::Overflow::Hidden);
        let dots = gtk::DrawingArea::new();
        dots.set_hexpand(true);
        dots.set_vexpand(true);
        dots.set_content_height(250);
        canvas.set_child(Some(&dots));
        let surface = gtk::Box::new(gtk::Orientation::Vertical, 14);
        let preview_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        preview_row.set_margin_top(16);
        preview_row.set_margin_start(20);
        preview_row.set_margin_end(20);
        preview_row.set_margin_bottom(16);
        let current_image = gtk::Image::builder().pixel_size(PREVIEW_SIZE).build();
        let hero_image = gtk::Image::builder().pixel_size(PREVIEW_SIZE).build();
        for (image, caption) in [(&current_image, "Сейчас"), (&hero_image, "Результат")]
        {
            let column = gtk::Box::new(gtk::Orientation::Vertical, 6);
            column.set_hexpand(true);
            image.set_halign(gtk::Align::Center);
            column.append(image);
            let caption_label = make_label(caption, &["sample-title"]);
            caption_label.set_xalign(0.5);
            column.append(&caption_label);
            preview_row.append(&column);
            if caption == "Сейчас" {
                let arrow = gtk::Image::builder()
                    .icon_name("go-next-symbolic")
                    .pixel_size(24)
                    .valign(gtk::Align::Center)
                    .build();
                arrow.add_css_class("preview-arrow");
                preview_row.append(&arrow);
            }
        }
        surface.append(&preview_row);
        canvas.add_overlay(&surface);
        canvas.set_measure_overlay(&surface, true);
        let dock_dark = gtk::ToggleButton::builder()
            .icon_name("weather-clear-symbolic")
            .tooltip_text("Переключить фон предпросмотра")
            .active(true)
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .margin_top(10)
            .margin_end(10)
            .build();
        dock_dark.add_css_class("flat");
        canvas.add_overlay(&dock_dark);
        editor.append(&canvas);
        let neighbour_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        neighbour_box.add_css_class("dock-preview");
        neighbour_box.add_css_class("dock-dark");
        neighbour_box.set_halign(gtk::Align::Center);
        neighbour_box.set_visible(false);
        editor.append(&neighbour_box);

        let scale_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        scale_row.append(&make_label("Масштаб", &["heading"]));
        let scale = gtk::Scale::with_range(
            gtk::Orientation::Horizontal,
            core::MIN_SCALE,
            core::MAX_SCALE,
            0.05,
        );
        scale.set_digits(2);
        scale.set_draw_value(false);
        scale.set_value(1.0);
        scale.set_hexpand(true);
        scale.set_tooltip_text(Some(
            "Размер иконки от 50 до 300 %. Выше 200 % края могут обрезаться.",
        ));
        let scale_label = make_label("100 %", &["scale-value"]);
        scale_label.set_xalign(1.0);
        scale_label.set_width_chars(6);
        let default_size = icon_button("edit-undo-symbolic", "Вернуть размер 100 %");
        default_size.add_css_class("flat");
        default_size.set_sensitive(false);
        let normalize_btn = icon_button("zoom-fit-best-symbolic", "Убрать прозрачные поля");
        scale_row.append(&scale);
        scale_row.append(&scale_label);
        scale_row.append(&default_size);
        scale_row.append(&normalize_btn);
        editor.append(&scale_row);

        let source_actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        source_actions.append(&make_label("Источник", &["heading"]));
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        source_actions.append(&spacer);
        let borrow_btn = gtk::Button::builder()
            .label("Из дока")
            .tooltip_text("Взять иконку этого приложения из дока")
            .visible(false)
            .build();
        let favorite_btn = icon_button("non-starred-symbolic", "Добавить в избранное");
        favorite_btn.add_css_class("flat");
        source_actions.append(&borrow_btn);
        source_actions.append(&favorite_btn);
        editor.append(&source_actions);
        let local = gtk::Box::new(gtk::Orientation::Vertical, 8);
        local.add_css_class("studio-source");
        let file_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let icon_entry = gtk::Entry::builder()
            .placeholder_text("Путь, ссылка или имя из темы")
            .hexpand(true)
            .build();
        icon_entry.set_primary_icon_name(Some("image-x-generic-symbolic"));
        let choose_btn = gtk::Button::builder()
            .label("Открыть")
            .icon_name("document-open-symbolic")
            .build();
        file_row.append(&icon_entry);
        file_row.append(&choose_btn);
        local.append(&file_row);
        local.append(&make_label(
            "Можно перетащить файл прямо на холст",
            &["dim-label", "caption"],
        ));
        editor.append(&local);

        let editor_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .vexpand(true)
            .build();
        editor_scroll.set_child(Some(&editor));
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(120)
            .vexpand(true)
            .build();
        stack.add_named(&placeholder, Some("placeholder"));
        stack.add_named(&editor_scroll, Some("editor"));
        stack.set_visible_child_name("placeholder");

        let action_bar = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        action_bar.set_margin_top(10);
        action_bar.set_margin_bottom(10);
        action_bar.set_margin_start(20);
        action_bar.set_margin_end(20);
        action_bar.set_visible(false);
        let status_label = ellipsized_label("", &["dim-label"], 36);
        status_label.set_hexpand(true);
        status_label.set_valign(gtk::Align::Center);
        let apply_btn = gtk::Button::builder()
            .label("Применить")
            .width_request(180)
            .valign(gtk::Align::Center)
            .build();
        apply_btn.add_css_class("suggested-action");
        apply_btn.add_css_class("pill");
        action_bar.append(&status_label);
        action_bar.append(&apply_btn);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.set_hexpand(true);
        content.append(&stack);
        content.append(&action_bar);
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        root.append(&sidebar);
        root.append(&content);
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&root));
        let toast_label = make_label("", &["toast"]);
        toast_label.set_halign(gtk::Align::Center);
        toast_label.set_valign(gtk::Align::End);
        toast_label.set_margin_bottom(18);
        toast_label.set_visible(false);
        overlay.add_overlay(&toast_label);
        window.set_child(Some(&overlay));

        let ui = Rc::new(Ui {
            window,
            sidebar,
            dock_tab,
            tray_tab,
            menu_btn,
            search,
            heading,
            count_label,
            custom_only,
            listbox,
            tray_icon,
            tray_label,
            repair_btn,
            stack,
            placeholder_title,
            placeholder_desc,
            name_label,
            id_label,
            export_btn,
            reset_btn,
            current_image,
            hero_image,
            neighbour_box,
            canvas,
            dots,
            scale,
            scale_label,
            default_size,
            normalize_btn,
            borrow_btn,
            favorite_btn,
            icon_entry,
            choose_btn,
            status_label,
            apply_btn,
            action_bar,
            dock_dark,
            toast_label,
            inner: RefCell::new(Inner {
                paths,
                tray_mode: false,
                online_hit: None,
                all_apps: Vec::new(),
                visible_apps: Vec::new(),
                desktop_apps: Vec::new(),
                selected_id: None,
                query: String::new(),
                custom_only: false,
                valid: false,
                applying: false,
                loading_editor: false,
                refreshing: false,
                source_frame: None,
                current_icon: String::new(),
                dock_source: None,
                effect: None,
                palette_colors: Vec::new(),
                accent: None,
                pins: Vec::new(),
                tray_backend: None,
                tray_supported: false,
                tray_status: "Трей недоступен".to_owned(),
                dark: true,
                neighbour_choice: None,
                preview_gen: 0,
                refresh_gen: 0,
                search_gen: 0,
                toast_gen: 0,
            }),
            monitors: RefCell::new(Vec::new()),
        });
        let weak_sidebar = ui.sidebar.downgrade();
        sidebar_toggle.connect_toggled(move |button| {
            if let Some(sidebar) = weak_sidebar.upgrade() {
                sidebar.set_visible(button.is_active());
            }
        });
        ui.connect(&ui);
        ui.start(&ui);
        ui
    }

    fn connect(&self, shared: &Shared) {
        self.add_extra_buttons(shared);
        let menu_popover = gtk::Popover::new();
        let menu_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        menu_box.set_margin_top(6);
        menu_box.set_margin_bottom(6);
        menu_box.set_margin_start(6);
        menu_box.set_margin_end(6);
        let import_btn = gtk::Button::with_label("Импорт из Shima");
        import_btn.add_css_class("flat");
        let reset_all_btn = gtk::Button::with_label("Сбросить все иконки…");
        reset_all_btn.add_css_class("flat");
        menu_box.append(&import_btn);
        menu_box.append(&reset_all_btn);
        menu_popover.set_child(Some(&menu_box));
        self.menu_btn.set_popover(Some(&menu_popover));
        let ui = shared.clone();
        let popover = menu_popover.clone();
        import_btn.connect_clicked(move |_| {
            popover.popdown();
            ui.import_shima(&ui);
        });
        let ui = shared.clone();
        let popover = menu_popover.clone();
        reset_all_btn.connect_clicked(move |_| {
            popover.popdown();
            ui.reset_all(&ui);
        });

        let ui = shared.clone();
        self.dock_tab.connect_toggled(move |button| {
            if button.is_active() {
                ui.switch_mode(&ui, false);
            }
        });
        let ui = shared.clone();
        self.tray_tab.connect_toggled(move |button| {
            if button.is_active() {
                ui.switch_mode(&ui, true);
            }
        });
        let ui = shared.clone();
        self.search.connect_search_changed(move |entry| {
            let generation = {
                let mut inner = ui.inner.borrow_mut();
                inner.query = entry.text().to_string();
                inner.search_gen += 1;
                inner.search_gen
            };
            let ui = ui.clone();
            glib::timeout_add_local_once(Duration::from_millis(160), move || {
                let current = ui.inner.borrow();
                if current.search_gen == generation && !current.applying {
                    drop(current);
                    ui.refresh(&ui, false);
                }
            });
        });
        let ui = shared.clone();
        self.custom_only.connect_toggled(move |button| {
            ui.inner.borrow_mut().custom_only = button.is_active();
            ui.refresh(&ui, false);
        });
        let ui = shared.clone();
        self.listbox.connect_row_selected(move |_, row| {
            if ui.inner.borrow().refreshing {
                return;
            }
            if let Some(row) = row {
                let index = row.index();
                if index >= 0 {
                    let app = ui.inner.borrow().visible_apps.get(index as usize).cloned();
                    if let Some(app) = app {
                        ui.inner.borrow_mut().selected_id = Some(app.app_id);
                        ui.load_selected(&ui);
                    }
                }
            }
        });
        let ui = shared.clone();
        self.repair_btn.connect_clicked(move |_| ui.heal_tray(&ui));
        let ui = shared.clone();
        self.export_btn.connect_clicked(move |_| ui.export_png(&ui));
        let ui = shared.clone();
        self.reset_btn.connect_clicked(move |_| ui.reset_one(&ui));
        let ui = shared.clone();
        self.scale.connect_value_changed(move |scale| {
            let value = scale.value();
            ui.scale_label.set_text(&format!("{:.0} %", value * 100.0));
            ui.default_size.set_sensitive((value - 1.0).abs() > 0.001);
            ui.update_hero();
        });
        let ui = shared.clone();
        self.default_size
            .connect_clicked(move |_| ui.scale.set_value(1.0));
        let ui = shared.clone();
        self.normalize_btn
            .connect_clicked(move |_| ui.normalize(&ui));
        let ui = shared.clone();
        self.borrow_btn.connect_clicked(move |_| ui.borrow_dock());
        let ui = shared.clone();
        self.favorite_btn.connect_clicked(move |_| ui.favorite(&ui));
        let ui = shared.clone();
        self.icon_entry.connect_changed(move |entry| {
            if ui.inner.borrow().loading_editor {
                return;
            }
            let value = entry.text().to_string();
            {
                let mut inner = ui.inner.borrow_mut();
                if inner
                    .online_hit
                    .as_ref()
                    .is_some_and(|hit| !same_icon_value(&value, &hit.path))
                {
                    inner.online_hit = None;
                }
            }
            entry.set_tooltip_text(Some(&entry.text()));
            let generation = {
                let mut inner = ui.inner.borrow_mut();
                inner.valid = false;
                inner.preview_gen += 1;
                inner.preview_gen
            };
            ui.update_apply();
            let ui = ui.clone();
            glib::timeout_add_local_once(Duration::from_millis(100), move || {
                if ui.inner.borrow().preview_gen == generation {
                    ui.preview(&ui);
                }
            });
        });
        let ui = shared.clone();
        self.choose_btn.connect_clicked(move |_| {
            let ui = ui.clone();
            choose_file(
                &ui.window.clone().upcast::<gtk::Window>(),
                "Выбрать иконку",
                false,
                None,
                move |path| {
                    ui.icon_entry.set_text(&path.to_string_lossy());
                },
            );
        });
        let ui = shared.clone();
        self.apply_btn.connect_clicked(move |_| ui.apply(&ui));
        let ui = shared.clone();
        self.dock_dark.connect_toggled(move |button| {
            let dark = button.is_active();
            ui.inner.borrow_mut().dark = dark;
            button.set_icon_name(if dark {
                "weather-clear-symbolic"
            } else {
                "weather-clear-night-symbolic"
            });
            ui.canvas
                .remove_css_class(if dark { "canvas-light" } else { "canvas-dark" });
            ui.canvas
                .add_css_class(if dark { "canvas-dark" } else { "canvas-light" });
            ui.dots.queue_draw();
        });
        let ui = shared.clone();
        self.dots.set_draw_func(move |_, cr, width, height| {
            if ui.inner.borrow().dark {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.105);
            } else {
                cr.set_source_rgba(0.11, 0.11, 0.23, 0.12);
            }
            let mut x = (width / 2) % 18;
            while x < width {
                let mut y = (height / 2) % 18;
                while y < height {
                    cr.arc(x as f64, y as f64, 0.92, 0.0, 6.284);
                    let _ = cr.fill();
                    y += 18;
                }
                x += 18;
            }
        });
        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        let ui = shared.clone();
        drop.connect_drop(move |_, value, _, _| {
            if let Ok(list) = value.get::<gdk::FileList>() {
                if let Some(path) = list.files().first().and_then(|file| file.path()) {
                    ui.icon_entry.set_text(&path.to_string_lossy());
                    return true;
                }
            }
            false
        });
        self.canvas.add_controller(drop);
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let ui = shared.clone();
        keys.connect_key_pressed(move |_, key, _, state| {
            if !state.contains(gdk::ModifierType::CONTROL_MASK) || ui.inner.borrow().applying {
                return glib::Propagation::Proceed;
            }
            match key {
                gdk::Key::f | gdk::Key::F => {
                    ui.search.grab_focus();
                    glib::Propagation::Stop
                }
                gdk::Key::_1 => {
                    ui.dock_tab.set_active(true);
                    glib::Propagation::Stop
                }
                gdk::Key::_2 => {
                    if ui.tray_tab.is_sensitive() {
                        ui.tray_tab.set_active(true);
                    }
                    glib::Propagation::Stop
                }
                gdk::Key::Return | gdk::Key::KP_Enter => {
                    ui.apply(&ui);
                    glib::Propagation::Stop
                }
                gdk::Key::s | gdk::Key::S => {
                    ui.export_png(&ui);
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
        self.window.add_controller(keys);
    }

    fn start(&self, shared: &Shared) {
        let paths = self.inner.borrow().paths.clone();
        let ui = shared.clone();
        spawn(
            move || {
                let mut config = err(core::load_config(&paths))?;
                Ok::<Vec<String>, String>(core::sync(&mut config, &paths))
            },
            move |result| match result {
                Ok(errors) => {
                    if let Some(error) = errors.first() {
                        ui.toast(&ui, &format!("Ошибка синхронизации: {error}"));
                    }
                    ui.refresh(&ui, true);
                    ui.update_tray_status(&ui);
                }
                Err(error) => {
                    ui.placeholder_title
                        .set_text("Не удалось открыть настройки");
                    ui.placeholder_desc.set_text(&error);
                    ui.stack.set_visible_child_name("placeholder");
                }
            },
        );
        let paths = self.inner.borrow().paths.clone();
        for path in [studio::pin_path(&paths), palette::wallpaper_path(&paths)] {
            let file = gio::File::for_path(&path);
            if let Ok(monitor) =
                file.monitor_file(gio::FileMonitorFlags::empty(), gio::Cancellable::NONE)
            {
                let ui = shared.clone();
                monitor.connect_changed(move |_, _, _, _| {
                    if !ui.inner.borrow().applying {
                        ui.refresh(&ui, false);
                    }
                });
                self.monitors.borrow_mut().push(monitor);
            }
        }
        let ui = shared.clone();
        glib::timeout_add_local(Duration::from_secs(3), move || {
            if !ui.inner.borrow().applying {
                ui.update_tray_status(&ui);
            }
            glib::ControlFlow::Continue
        });
    }

    fn toast(&self, shared: &Shared, message: &str) {
        let generation = {
            let mut inner = self.inner.borrow_mut();
            inner.toast_gen += 1;
            inner.toast_gen
        };
        self.toast_label.set_text(message);
        self.toast_label.set_visible(true);
        let ui = shared.clone();
        glib::timeout_add_local_once(Duration::from_millis(3500), move || {
            if ui.inner.borrow().toast_gen == generation {
                ui.toast_label.set_visible(false);
            }
        });
    }

    fn switch_mode(&self, shared: &Shared, tray_mode: bool) {
        {
            let mut inner = self.inner.borrow_mut();
            if inner.tray_mode == tray_mode {
                return;
            }
            inner.tray_mode = tray_mode;
            inner.query.clear();
            inner.selected_id = None;
            inner.neighbour_choice = None;
        }
        self.search.set_text("");
        self.heading.set_text(if tray_mode {
            "Значки трея"
        } else {
            "Приложения"
        });
        self.refresh(shared, true);
        self.update_tray_status(shared);
    }

    fn refresh(&self, shared: &Shared, reload_selected: bool) {
        let (paths, tray_mode, query, custom_only, selected_id, generation) = {
            let mut inner = self.inner.borrow_mut();
            inner.refresh_gen += 1;
            (
                inner.paths.clone(),
                inner.tray_mode,
                inner.query.clone(),
                inner.custom_only,
                inner.selected_id.clone(),
                inner.refresh_gen,
            )
        };
        let ui = shared.clone();
        spawn(
            move || {
                let config = err(core::load_config(&paths))?;
                let desktop_apps = core::list_apps(&paths);
                let all_apps = if tray_mode {
                    let items = tray::current_items(&paths).unwrap_or_default();
                    tray::live_apps(&items, &config)
                        .into_iter()
                        .map(|app| GuiApp {
                            custom: scope_string(&config, true, "overrides", &app.app_id),
                            app_id: app.app_id,
                            name: app.name,
                            icon: app.icon,
                            capability: app.capability,
                        })
                        .collect()
                } else {
                    desktop_apps
                        .iter()
                        .map(|app| GuiApp {
                            custom: scope_string(&config, false, "overrides", &app.app_id),
                            app_id: app.app_id.clone(),
                            name: app.name.clone(),
                            icon: app.icon.clone(),
                            capability: String::new(),
                        })
                        .collect()
                };
                let settings = studio::palette_settings(&config);
                let accent = palette::wallpaper_accent(&paths);
                let effect = studio::effect_for(&settings, tray_mode, accent.as_deref());
                let colors = palette::effective_colors(
                    &palette::colors(&config),
                    settings.wallpaper,
                    accent.as_deref(),
                );
                Ok::<RefreshData, String>(RefreshData {
                    all_apps,
                    desktop_apps,
                    effect,
                    colors,
                    accent,
                    pins: studio::pins(&paths),
                    status: tray::status(&paths),
                })
            },
            move |result| {
                if ui.inner.borrow().refresh_gen != generation {
                    return;
                }
                let data = match result {
                    Ok(data) => data,
                    Err(error) => {
                        ui.placeholder_title
                            .set_text("Не удалось открыть настройки");
                        ui.placeholder_desc.set_text(&error);
                        ui.stack.set_visible_child_name("placeholder");
                        ui.action_bar.set_visible(false);
                        return;
                    }
                };
                let custom_count = data
                    .all_apps
                    .iter()
                    .filter(|app| app.custom.is_some())
                    .count();
                let mut visible: Vec<GuiApp> = data
                    .all_apps
                    .iter()
                    .filter(|app| {
                        studio::matches_text(&app.name, &app.app_id, &query)
                            && (!custom_only || app.custom.is_some())
                    })
                    .cloned()
                    .collect();
                visible.sort_by_key(|app| app.custom.is_none());
                let selected_index = selected_id.as_ref().and_then(|id| {
                    visible
                        .iter()
                        .position(|app| app.app_id.eq_ignore_ascii_case(id))
                });
                let selection_changed = selected_index.is_none() && !visible.is_empty();
                let chosen_id = selected_index
                    .and_then(|index| visible.get(index))
                    .or_else(|| visible.first())
                    .map(|app| app.app_id.clone());
                {
                    let mut inner = ui.inner.borrow_mut();
                    inner.all_apps = data.all_apps;
                    inner.visible_apps = visible.clone();
                    inner.desktop_apps = data.desktop_apps;
                    inner.effect = data.effect;
                    inner.palette_colors = data.colors;
                    inner.accent = data.accent;
                    inner.pins = data.pins;
                    inner.selected_id = chosen_id;
                    inner.refreshing = true;
                }
                ui.update_tray_widgets(&data.status);
                ui.heading.set_text(if tray_mode {
                    "Значки трея"
                } else {
                    "Приложения"
                });
                ui.count_label.set_text(&visible.len().to_string());
                ui.custom_only
                    .set_tooltip_text(Some(&format!("Только свои · {custom_count}")));
                while let Some(child) = ui.listbox.first_child() {
                    ui.listbox.remove(&child);
                }
                let effect = ui.inner.borrow().effect.clone();
                let backend = ui.inner.borrow().tray_backend.clone();
                for app in &visible {
                    let row = gtk::ListBoxRow::new();
                    row.add_css_class("app-row");
                    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                    hbox.set_margin_top(7);
                    hbox.set_margin_bottom(7);
                    hbox.set_margin_start(10);
                    hbox.set_margin_end(10);
                    hbox.append(&icon_image(&app.display_icon(), 34, effect.as_ref()));
                    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 2);
                    vbox.set_hexpand(true);
                    vbox.set_valign(gtk::Align::Center);
                    vbox.append(&ellipsized_label(&app.name, &["app-name"], 19));
                    vbox.append(&ellipsized_label(&app.app_id, &["app-caption"], 21));
                    hbox.append(&vbox);
                    if tray_mode
                        && backend.as_deref() == Some("sni")
                        && !app.capability.is_empty()
                        && app.capability != "replaceable"
                    {
                        let badge = make_label("только превью", &["warn-badge"]);
                        badge.set_valign(gtk::Align::Center);
                        badge.set_tooltip_text(Some(
                            "Хост трея не даёт заменить эту иконку снаружи",
                        ));
                        hbox.append(&badge);
                    } else if app.custom.is_some() {
                        let badge = make_label("своя", &["custom-badge"]);
                        badge.set_valign(gtk::Align::Center);
                        hbox.append(&badge);
                    }
                    row.set_child(Some(&hbox));
                    ui.listbox.append(&row);
                }
                if let Some(index) =
                    selected_index.or(if visible.is_empty() { None } else { Some(0) })
                {
                    if let Some(row) = ui.listbox.row_at_index(index as i32) {
                        ui.listbox.select_row(Some(&row));
                    }
                }
                ui.inner.borrow_mut().refreshing = false;
                if visible.is_empty() {
                    ui.placeholder_title.set_text(if tray_mode {
                        "Трей"
                    } else {
                        "Приложения"
                    });
                    let description = if tray_mode && query.trim().is_empty() {
                        ui.inner.borrow().tray_status.clone()
                    } else if custom_only && query.trim().is_empty() {
                        "Своих иконок пока нет".to_owned()
                    } else {
                        "Ничего не найдено".to_owned()
                    };
                    ui.placeholder_desc.set_text(&description);
                    ui.stack.set_visible_child_name("placeholder");
                    ui.action_bar.set_visible(false);
                } else if reload_selected || selection_changed {
                    ui.load_selected(&ui);
                }
            },
        );
    }

    fn update_tray_widgets(&self, status: &tray::TrayStatus) {
        let healthy = status.supported && status.connected && !status.stale && !status.conflict;
        let text = if status.conflict {
            "Трей: конфликт overlay"
        } else if !status.supported {
            "Трей недоступен"
        } else if healthy {
            "Трей подключён"
        } else if status.backend.as_deref() == Some("ryoku") {
            "Ryoku-трей требует ремонта"
        } else {
            "Нет связи с треем"
        };
        {
            let mut inner = self.inner.borrow_mut();
            inner.tray_backend = status.backend.clone();
            inner.tray_supported = status.supported;
            inner.tray_status = text.to_owned();
        }
        self.tray_label.set_text(text);
        self.tray_label
            .set_tooltip_text(if status.error.is_empty() {
                None
            } else {
                Some(status.error.as_str())
            });
        self.tray_icon.set_icon_name(Some(if healthy {
            "emblem-ok-symbolic"
        } else {
            "dialog-warning-symbolic"
        }));
        self.tray_icon.remove_css_class("success");
        self.tray_icon.remove_css_class("warning");
        self.tray_icon
            .add_css_class(if healthy { "success" } else { "warning" });
        self.repair_btn.set_visible(status.supported);
        self.repair_btn.set_sensitive(!status.conflict);
        if !self.inner.borrow().tray_mode {
            self.tray_tab.set_sensitive(status.supported);
        }
    }

    fn update_tray_status(&self, shared: &Shared) {
        let (paths, tray_mode) = {
            let inner = self.inner.borrow();
            (inner.paths.clone(), inner.tray_mode)
        };
        let ui = shared.clone();
        spawn(
            move || {
                let status = tray::status(&paths);
                let apps = if tray_mode {
                    let config = core::load_config(&paths).ok();
                    let items = tray::current_items(&paths).unwrap_or_default();
                    config.map(|config| {
                        tray::live_apps(&items, &config)
                            .into_iter()
                            .map(|app| GuiApp {
                                custom: scope_string(&config, true, "overrides", &app.app_id),
                                app_id: app.app_id,
                                name: app.name,
                                icon: app.icon,
                                capability: app.capability,
                            })
                            .collect::<Vec<_>>()
                    })
                } else {
                    None
                };
                (status, apps)
            },
            move |(status, apps)| {
                ui.update_tray_widgets(&status);
                if let Some(apps) = apps {
                    let changed = {
                        let inner = ui.inner.borrow();
                        inner.all_apps.len() != apps.len()
                            || inner.all_apps.iter().zip(apps.iter()).any(|(a, b)| {
                                a.app_id != b.app_id
                                    || a.name != b.name
                                    || a.icon != b.icon
                                    || a.capability != b.capability
                                    || a.custom != b.custom
                            })
                    };
                    if changed && !ui.inner.borrow().applying {
                        ui.refresh(&ui, false);
                    }
                }
            },
        );
    }

    fn load_selected(&self, shared: &Shared) {
        let (app, tray_mode, paths) = {
            let inner = self.inner.borrow();
            (inner.selected(), inner.tray_mode, inner.paths.clone())
        };
        let Some(app) = app else {
            return;
        };
        let config = match core::load_config(&paths) {
            Ok(config) => config,
            Err(error) => {
                self.toast(shared, &format!("Не удалось открыть настройки: {error}"));
                return;
            }
        };
        let custom = scope_string(&config, tray_mode, "overrides", &app.app_id);
        let current = custom.clone().unwrap_or_else(|| app.icon.clone());
        let source =
            source_value(&config, tray_mode, &app.app_id).unwrap_or_else(|| current.clone());
        let scale = scope_scale(&config, tray_mode, &app.app_id);
        let mut dock_source = None;
        if tray_mode {
            let desktop = self
                .inner
                .borrow()
                .desktop_apps
                .iter()
                .find(|desktop| desktop.app_id.eq_ignore_ascii_case(&app.app_id))
                .cloned();
            if let Some(desktop) = desktop {
                if !desktop.icon.is_empty() {
                    let value = source_value(&config, false, &desktop.app_id)
                        .unwrap_or_else(|| desktop.icon.clone());
                    let dock_scale =
                        if scope_string(&config, false, "overrides", &desktop.app_id).is_some() {
                            scope_scale(&config, false, &desktop.app_id)
                        } else {
                            2.0
                        };
                    dock_source = Some((value, dock_scale));
                }
            }
        }
        {
            let mut inner = self.inner.borrow_mut();
            inner.current_icon = current.clone();
            inner.dock_source = dock_source.clone();
            inner.loading_editor = true;
            inner.preview_gen += 1;
        }
        self.name_label.set_text(&app.name);
        self.id_label.set_text(&app.app_id);
        self.apply_btn.set_label(if tray_mode {
            "Применить для трея"
        } else {
            "Применить для дока"
        });
        self.reset_btn.set_visible(custom.is_some());
        self.borrow_btn.set_visible(dock_source.is_some());
        let effect = self.inner.borrow().effect.clone();
        show_icon(&self.current_image, &current, effect.as_ref());
        self.icon_entry.set_text(&shorten_home(&source));
        self.icon_entry.set_position(-1);
        self.scale.set_value(scale);
        self.inner.borrow_mut().loading_editor = false;
        self.stack.set_visible_child_name("editor");
        self.action_bar.set_visible(true);
        self.preview(shared);
    }

    fn preview(&self, shared: &Shared) {
        let value = self.icon_entry.text().trim().to_owned();
        let (paths, current, effect, generation) = {
            let mut inner = self.inner.borrow_mut();
            inner.preview_gen += 1;
            inner.valid = false;
            inner.source_frame = None;
            (
                inner.paths.clone(),
                inner.current_icon.clone(),
                inner.effect.clone(),
                inner.preview_gen,
            )
        };
        self.status_label.set_tooltip_text(None);
        if value.is_empty() {
            self.status_label.set_text("Файл не выбран");
            show_icon(&self.hero_image, &current, effect.as_ref());
            self.update_apply();
            return;
        }
        if is_url(&value) {
            let cached = core::download_path(&value, &paths);
            if cached.is_file() {
                self.preview_file(shared, cached, generation, None);
            } else {
                self.inner.borrow_mut().valid = true;
                self.status_label
                    .set_text("Ссылка загрузится при применении");
                show_icon(&self.hero_image, &current, effect.as_ref());
                self.update_apply();
            }
            return;
        }
        if !value.contains('/') {
            if !theme_has_icon(&value) {
                self.status_label.set_text("Нет такой иконки в теме");
                self.hero_image
                    .set_icon_name(Some("image-missing-symbolic"));
                self.update_apply();
                return;
            }
            if let Some(path) = theme_file(&value, PREVIEW_SIZE * 2) {
                self.preview_file(shared, path, generation, Some("Иконка из темы".to_owned()));
            } else {
                self.inner.borrow_mut().valid = true;
                self.status_label.set_text("Иконка из темы");
                self.hero_image.set_icon_name(Some(&value));
                self.update_apply();
            }
            return;
        }
        self.preview_file(shared, PathBuf::from(expand_home(&value)), generation, None);
    }

    fn preview_file(
        &self,
        shared: &Shared,
        path: PathBuf,
        generation: u64,
        status_override: Option<String>,
    ) {
        let ui = shared.clone();
        spawn(
            move || {
                let result = load_frame(&path);
                (path, result)
            },
            move |(path, result)| {
                if ui.inner.borrow().preview_gen != generation {
                    return;
                }
                let result = match result {
                    Ok(value) => Ok(value),
                    Err(error) => frame_from_pixbuf(&path, 640)
                        .map(|frame| {
                            let (width, height) = (frame.width(), frame.height());
                            (frame, width, height)
                        })
                        .ok_or(error),
                };
                match result {
                    Ok((frame, width, height)) => {
                        {
                            let mut inner = ui.inner.borrow_mut();
                            inner.valid = true;
                            inner.source_frame = Some(Rc::new(frame));
                        }
                        let status = status_override.unwrap_or_else(|| {
                            let extension = path
                                .extension()
                                .and_then(|value| value.to_str())
                                .unwrap_or("файл")
                                .to_uppercase();
                            format!("{extension} · {width}×{height}")
                        });
                        ui.status_label.set_text(&status);
                        ui.update_hero();
                    }
                    Err(error) => {
                        ui.inner.borrow_mut().valid = false;
                        ui.status_label.set_text("Не удалось открыть файл");
                        ui.status_label.set_tooltip_text(Some(&error));
                        ui.hero_image.set_icon_name(Some("image-missing-symbolic"));
                    }
                }
                ui.update_apply();
            },
        );
    }

    fn update_hero(&self) {
        let (frame, effect) = {
            let inner = self.inner.borrow();
            (inner.source_frame.clone(), inner.effect.clone())
        };
        if let Some(frame) = frame {
            if let Ok(canvas) =
                studio::scaled_canvas_side(&frame, self.scale.value(), PREVIEW_SIZE as u32 * 2)
            {
                show_frame(&self.hero_image, &canvas, effect.as_ref());
            }
        }
        self.update_neighbours();
    }

    fn update_apply(&self) {
        let inner = self.inner.borrow();
        let selected = inner.selected();
        let editable = selected
            .as_ref()
            .map(|app| inner.editable(app))
            .unwrap_or(false);
        self.apply_btn
            .set_sensitive(inner.valid && !inner.applying && editable);
        self.apply_btn
            .set_tooltip_text(Some(if !editable && selected.is_some() {
                "Хост трея не даёт заменить эту иконку снаружи"
            } else {
                "Применить · Ctrl+Enter"
            }));
        self.export_btn
            .set_sensitive(inner.valid && inner.source_frame.is_some() && !inner.applying);
        self.favorite_btn
            .set_sensitive(selected.is_some() && !self.icon_entry.text().trim().is_empty());
    }

    fn set_applying(&self, applying: bool) {
        self.inner.borrow_mut().applying = applying;
        for widget in [
            self.dock_tab.clone().upcast::<gtk::Widget>(),
            self.tray_tab.clone().upcast::<gtk::Widget>(),
            self.menu_btn.clone().upcast::<gtk::Widget>(),
            self.search.clone().upcast::<gtk::Widget>(),
            self.custom_only.clone().upcast::<gtk::Widget>(),
            self.listbox.clone().upcast::<gtk::Widget>(),
            self.stack.clone().upcast::<gtk::Widget>(),
        ] {
            widget.set_sensitive(!applying);
        }
        if applying {
            self.apply_btn.set_label("Применяю…");
            self.apply_btn.set_sensitive(false);
        } else {
            let tray_mode = self.inner.borrow().tray_mode;
            self.apply_btn.set_label(if tray_mode {
                "Применить для трея"
            } else {
                "Применить для дока"
            });
            self.update_apply();
        }
    }

    fn apply(&self, shared: &Shared) {
        let (app, tray_mode, paths) = {
            let inner = self.inner.borrow();
            if !inner.valid || inner.applying {
                return;
            }
            (inner.selected(), inner.tray_mode, inner.paths.clone())
        };
        let Some(app) = app else {
            return;
        };
        if !self.inner.borrow().editable(&app) {
            return;
        }
        let value = self.icon_entry.text().trim().to_owned();
        let scale = self.scale.value();
        self.set_applying(true);
        let ui = shared.clone();
        spawn(
            move || {
                with_history(&paths, || {
                    if tray_mode {
                        let aliases = tray::aliases(&app.app_id, &app.name);
                        err(core::set_tray(&app.app_id, &value, scale, aliases, &paths))?;
                        err(tray::install(&paths))?;
                    } else {
                        err(core::set_override(&app.app_id, &value, scale, &paths))?;
                        err(palette::ensure_dock(&paths))?;
                    }
                    Ok(())
                })
            },
            move |result| {
                ui.set_applying(false);
                match result {
                    Ok(()) => {
                        ui.toast(&ui, "Иконка применена");
                        ui.refresh(&ui, true);
                        ui.update_tray_status(&ui);
                    }
                    Err(error) => {
                        ui.toast(&ui, &format!("Не удалось применить иконку: {error}"));
                        ui.refresh(&ui, false);
                    }
                }
            },
        );
    }

    fn reset_one(&self, shared: &Shared) {
        let (app, tray_mode, paths) = {
            let inner = self.inner.borrow();
            (inner.selected(), inner.tray_mode, inner.paths.clone())
        };
        let Some(app) = app else {
            return;
        };
        let ui = shared.clone();
        spawn(
            move || {
                with_history(&paths, || {
                    if tray_mode {
                        err(core::reset_tray(&app.app_id, &paths))?;
                        err(tray::install(&paths)).map_err(|error| {
                            format!("Иконка сброшена, трей требует ремонта: {error}")
                        })?;
                    } else {
                        err(core::reset_override(&app.app_id, &paths))?;
                    }
                    Ok(())
                })
            },
            move |result| {
                match result {
                    Ok(()) => ui.toast(&ui, "Иконка сброшена"),
                    Err(error) => ui.toast(&ui, &error),
                }
                ui.refresh(&ui, true);
                ui.update_tray_status(&ui);
            },
        );
    }

    fn reset_all(&self, shared: &Shared) {
        let ui = shared.clone();
        confirm(
            &self.window.clone().upcast::<gtk::Window>(),
            "Сбросить все иконки?",
            "Для всех приложений вернутся прежние иконки.",
            "Сбросить все",
            move || {
                let paths = ui.inner.borrow().paths.clone();
                let ui = ui.clone();
                spawn(
                    move || {
                        with_history(&paths, || {
                            err(core::reset_all(&paths))?;
                            if tray::status(&paths).supported {
                                err(tray::install(&paths)).map_err(|error| {
                                    format!("Иконки сброшены, трей требует ремонта: {error}")
                                })?;
                            }
                            Ok(())
                        })
                    },
                    move |result| {
                        match result {
                            Ok(()) => ui.toast(&ui, "Все иконки сброшены"),
                            Err(error) => ui.toast(&ui, &error),
                        }
                        ui.refresh(&ui, true);
                        ui.update_tray_status(&ui);
                    },
                );
            },
        );
    }

    fn import_shima(&self, shared: &Shared) {
        let paths = self.inner.borrow().paths.clone();
        let ui = shared.clone();
        spawn(
            move || {
                with_history(&paths, || {
                    let count = err(core::import_shima(None, &paths))?;
                    let _ = palette::ensure_dock(&paths);
                    Ok(count)
                })
            },
            move |result| {
                match result {
                    Ok(count) => ui.toast(&ui, &format!("Импортировано: {count}")),
                    Err(error) => ui.toast(&ui, &format!("Ошибка импорта: {error}")),
                }
                ui.refresh(&ui, true);
            },
        );
    }

    fn heal_tray(&self, shared: &Shared) {
        let paths = self.inner.borrow().paths.clone();
        self.repair_btn.set_sensitive(false);
        let ui = shared.clone();
        spawn(
            move || err(tray::heal(&paths)),
            move |result| {
                ui.repair_btn.set_sensitive(true);
                match result {
                    Ok(true) => ui.toast(&ui, "Трей починен"),
                    Ok(false) => ui.toast(&ui, "Трей уже в порядке"),
                    Err(error) => ui.toast(&ui, &format!("Не удалось починить трей: {error}")),
                }
                ui.update_tray_status(&ui);
                if ui.inner.borrow().tray_mode {
                    ui.refresh(&ui, false);
                }
            },
        );
    }

    fn borrow_dock(&self) {
        if let Some((value, scale)) = self.inner.borrow().dock_source.clone() {
            self.icon_entry.set_text(&shorten_home(&value));
            self.scale.set_value(scale);
        }
    }

    fn normalize(&self, shared: &Shared) {
        let value = self.icon_entry.text().trim().to_owned();
        if value.is_empty() {
            return;
        }
        let paths = self.inner.borrow().paths.clone();
        let ui = shared.clone();
        spawn(
            move || {
                let path = if is_url(&value) {
                    err(core::download_url(&value, &paths))?
                } else if value.contains('/') {
                    PathBuf::from(expand_home(&value))
                } else {
                    return Err(format!("Не найдена иконка темы: {value}"));
                };
                err(studio::normalized_file(&paths.data, &path))
            },
            move |result| match result {
                Ok(path) => {
                    ui.icon_entry.set_text(&path.to_string_lossy());
                    ui.scale.set_value(1.0);
                }
                Err(error) => ui.toast(&ui, &error),
            },
        );
    }

    fn favorite(&self, shared: &Shared) {
        let (app, paths, attribution) = {
            let inner = self.inner.borrow();
            (
                inner.selected(),
                inner.paths.clone(),
                inner.online_hit.clone(),
            )
        };
        let Some(app) = app else {
            return;
        };
        let entry_value = self.icon_entry.text().trim().to_owned();
        let attribution = attribution.filter(|hit| same_icon_value(&entry_value, &hit.path));
        let mut value = expand_home(&entry_value);
        if !value.contains('/') && !is_url(&value) {
            match theme_file(&value, 256) {
                Some(path) => value = path.to_string_lossy().into_owned(),
                None => {
                    self.toast(shared, "Не найдена иконка");
                    return;
                }
            }
        }
        let ui = shared.clone();
        spawn(
            move || match attribution {
                Some(hit) => err(library::add_favorite_with_author(
                    &paths,
                    &value,
                    &hit.title,
                    &hit.source,
                    &hit.author,
                )),
                None => err(library::add_favorite(&paths, &value, &app.name, "")),
            },
            move |result| match result {
                Ok(()) => ui.toast(&ui, "Сохранено в избранное"),
                Err(error) => ui.toast(&ui, &error),
            },
        );
    }

    fn export_png(&self, shared: &Shared) {
        let (app, frame, effect) = {
            let inner = self.inner.borrow();
            (
                inner.selected(),
                inner.source_frame.clone(),
                inner.effect.clone(),
            )
        };
        let (Some(app), Some(frame)) = (app, frame) else {
            return;
        };
        let scale = self.scale.value();
        let ui = shared.clone();
        choose_file(
            &self.window.clone().upcast::<gtk::Window>(),
            "Экспортировать иконку",
            true,
            Some(&format!("{}.png", sanitize(&app.app_id))),
            move |path| {
                let frame = (*frame).clone();
                let ui = ui.clone();
                spawn(
                    move || err(studio::export_png(&path, &frame, scale, effect.as_ref())),
                    move |result| match result {
                        Ok(()) => ui.toast(&ui, "PNG сохранён"),
                        Err(error) => ui.toast(&ui, &format!("Не удалось сохранить PNG: {error}")),
                    },
                );
            },
        );
    }
}

type IdSet = std::collections::HashSet<String>;

fn dialog_window(
    parent: &gtk::Window,
    title: &str,
    width: i32,
    height: i32,
) -> (gtk::Window, gtk::Box) {
    let window = gtk::Window::builder()
        .title(title)
        .transient_for(parent)
        .modal(true)
        .destroy_with_parent(true)
        .default_width(width)
        .default_height(height)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.set_margin_top(16);
    content.set_margin_bottom(16);
    content.set_margin_start(16);
    content.set_margin_end(16);
    window.set_child(Some(&content));
    (window, content)
}

fn clear_box(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

fn clear_flow(container: &gtk::FlowBox) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

fn scrolled(child: &impl glib::object::IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .vexpand(true)
        .build();
    scroll.set_child(Some(child));
    scroll
}

fn studio_app(app: &GuiApp) -> studio::StudioApp {
    studio::StudioApp {
        app_id: app.app_id.clone(),
        name: app.name.clone(),
        icon: app.display_icon(),
        original_icon: app.icon.clone(),
    }
}

impl Ui {
    fn add_extra_buttons(&self, shared: &Shared) {
        self.sidebar
            .append(&make_label("Каталог и предпросмотр", &["heading"]));
        let grid = gtk::Grid::new();
        grid.set_column_spacing(6);
        grid.set_row_spacing(6);
        grid.set_column_homogeneous(true);
        let catalog_btn = gtk::Button::builder()
            .label("Каталог")
            .tooltip_text("Онлайн-поиск иконок")
            .build();
        let variants_btn = gtk::Button::builder()
            .label("Из наборов")
            .tooltip_text("Варианты этой иконки из сохранённых наборов")
            .build();
        let neighbours_btn = gtk::Button::builder()
            .label("Соседи")
            .tooltip_text("Выбрать соседние иконки для предпросмотра")
            .build();
        grid.attach(&catalog_btn, 0, 0, 1, 1);
        grid.attach(&variants_btn, 1, 0, 1, 1);
        grid.attach(&neighbours_btn, 0, 1, 2, 1);
        let palette_btn = gtk::Button::builder()
            .label("Палитра")
            .tooltip_text("Цвета иконок дока, трея и панели")
            .build();
        let library_btn = gtk::Button::builder()
            .label("Библиотека")
            .tooltip_text("Наборы, избранное, история и массовое редактирование")
            .build();
        grid.attach(&palette_btn, 0, 2, 1, 1);
        grid.attach(&library_btn, 1, 2, 1, 1);
        self.sidebar.append(&grid);
        let ui = shared.clone();
        catalog_btn.connect_clicked(move |_| ui.open_catalog(&ui));
        let ui = shared.clone();
        variants_btn.connect_clicked(move |_| ui.open_variants(&ui));
        let ui = shared.clone();
        neighbours_btn.connect_clicked(move |_| ui.open_neighbours(&ui));
        let ui = shared.clone();
        palette_btn.connect_clicked(move |_| ui.open_palette(&ui));
        let ui = shared.clone();
        library_btn.connect_clicked(move |_| ui.open_library(&ui));
    }

    fn selected_or_toast(&self, shared: &Shared) -> Option<GuiApp> {
        if self.inner.borrow().applying {
            self.toast(shared, "Дождитесь окончания применения");
            return None;
        }
        let selected = self.inner.borrow().selected();
        if selected.is_none() {
            self.toast(shared, "Сначала выберите приложение");
        }
        selected
    }

    fn open_palette(&self, shared: &Shared) {
        if self.inner.borrow().applying {
            self.toast(shared, "Дождитесь окончания применения");
            return;
        }
        PaletteDialog::open(shared);
    }

    fn open_library(&self, shared: &Shared) {
        if self.inner.borrow().applying {
            self.toast(shared, "Дождитесь окончания применения");
            return;
        }
        let (selected, tray_mode) = {
            let inner = self.inner.borrow();
            (inner.selected(), inner.tray_mode)
        };
        LibraryDialog::open(shared, selected, tray_mode);
    }

    fn open_catalog(&self, shared: &Shared) {
        if let Some(app) = self.selected_or_toast(shared) {
            CatalogDialog::open(shared, app);
        }
    }

    fn open_neighbours(&self, shared: &Shared) {
        if let Some(app) = self.selected_or_toast(shared) {
            NeighboursDialog::open(shared, app);
        }
    }

    fn open_variants(&self, shared: &Shared) {
        let Some(app) = self.selected_or_toast(shared) else {
            return;
        };
        let (window, content) = dialog_window(
            &self.window.clone().upcast::<gtk::Window>(),
            "Иконки из наборов",
            520,
            560,
        );
        content.append(&make_label(&app.name, &["title-3"]));
        let status = make_label("Загрузка…", &["dim-label"]);
        content.append(&status);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 8);
        content.append(&scrolled(&list));
        let close_btn = gtk::Button::with_label("Закрыть");
        close_btn.set_halign(gtk::Align::End);
        content.append(&close_btn);
        let weak = window.downgrade();
        close_btn.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade() {
                window.close();
            }
        });
        window.present();
        let paths = self.inner.borrow().paths.clone();
        let effect = self.inner.borrow().effect.clone();
        let app_id = app.app_id.clone();
        let ui = shared.clone();
        spawn(
            move || err(studio::variants_in(&paths.data, &app_id)),
            move |result| match result {
                Ok(variants) if variants.is_empty() => {
                    status.set_text("В наборах нет вариантов для этого приложения");
                }
                Ok(variants) => {
                    status.set_text(&format!("Вариантов: {}", variants.len()));
                    for variant in variants {
                        let button = gtk::Button::new();
                        button.add_css_class("icon-card");
                        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                        let path_text = variant.path.to_string_lossy().into_owned();
                        row.append(&icon_image(&path_text, 48, effect.as_ref()));
                        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
                        text.set_hexpand(true);
                        text.set_valign(gtk::Align::Center);
                        text.append(&ellipsized_label(&variant.pack, &["app-name"], 28));
                        text.append(&make_label(
                            &format!("Масштаб {:.0} %", variant.scale * 100.0),
                            &["dim-label", "caption"],
                        ));
                        row.append(&text);
                        button.set_child(Some(&row));
                        let ui = ui.clone();
                        let window = window.clone();
                        let scale = variant.scale;
                        button.connect_clicked(move |_| {
                            ui.icon_entry.set_text(&path_text);
                            ui.scale.set_value(scale);
                            window.close();
                        });
                        list.append(&button);
                    }
                }
                Err(error) => status.set_text(&format!("Не удалось прочитать наборы: {error}")),
            },
        );
    }

    fn update_neighbours(&self) {
        clear_box(&self.neighbour_box);
        let (apps, selected, choice, pins, effect, dark, frame) = {
            let inner = self.inner.borrow();
            (
                inner.all_apps.clone(),
                inner.selected(),
                inner.neighbour_choice.clone(),
                inner.pins.clone(),
                inner.effect.clone(),
                inner.dark,
                inner.source_frame.clone(),
            )
        };
        let Some(selected) = selected else {
            self.neighbour_box.set_visible(false);
            return;
        };
        if apps.len() < 2 {
            self.neighbour_box.set_visible(false);
            return;
        }
        self.neighbour_box.set_visible(true);
        self.neighbour_box.remove_css_class("dock-dark");
        self.neighbour_box.remove_css_class("dock-light");
        self.neighbour_box
            .add_css_class(if dark { "dock-dark" } else { "dock-light" });
        let studio_apps: Vec<studio::StudioApp> = apps.iter().map(studio_app).collect();
        let neighbours =
            studio::neighbours(&studio_apps, &studio_app(&selected), choice.as_ref(), &pins);
        for neighbour in neighbours {
            let is_selected = neighbour.app_id.eq_ignore_ascii_case(&selected.app_id);
            let wrapper = gtk::Box::new(gtk::Orientation::Vertical, 4);
            if is_selected {
                wrapper.add_css_class("active-sample");
            }
            let image = gtk::Image::builder().pixel_size(44).build();
            image.set_halign(gtk::Align::Center);
            if is_selected {
                if let Some(frame) = &frame {
                    if let Ok(canvas) = studio::scaled_canvas_side(frame, self.scale.value(), 88) {
                        show_frame(&image, &canvas, effect.as_ref());
                    } else {
                        show_icon(&image, &neighbour.icon, effect.as_ref());
                    }
                } else {
                    show_icon(&image, &neighbour.icon, effect.as_ref());
                }
            } else {
                show_icon(&image, &neighbour.icon, effect.as_ref());
            }
            wrapper.append(&image);
            let label = ellipsized_label(&neighbour.name, &["caption"], 12);
            label.set_xalign(0.5);
            wrapper.append(&label);
            self.neighbour_box.append(&wrapper);
        }
    }
}

struct CatalogDialog {
    ui: Shared,
    window: gtk::Window,
    entry: gtk::Entry,
    status: gtk::Label,
    spinner: gtk::Spinner,
    chips: gtk::Box,
    flow: gtk::FlowBox,
    hits: RefCell<Vec<crate::providers::Hit>>,
    filter: RefCell<Option<String>>,
    preview_images: RefCell<Vec<(String, gtk::Image)>>,
    generation: std::cell::Cell<u64>,
}

impl CatalogDialog {
    fn open(ui: &Shared, app: GuiApp) {
        let (window, content) = dialog_window(
            &ui.window.clone().upcast::<gtk::Window>(),
            "Каталог иконок",
            760,
            640,
        );
        let search_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let entry = gtk::Entry::builder()
            .placeholder_text("Название приложения, например Telegram")
            .hexpand(true)
            .build();
        entry.set_text(&app.name);
        entry.set_position(-1);
        let authors_btn = gtk::MenuButton::builder()
            .label("Авторы")
            .tooltip_text("Наборы авторов macOSicons")
            .build();
        let search_btn = gtk::Button::with_label("Найти");
        search_btn.add_css_class("suggested-action");
        let spinner = gtk::Spinner::new();
        spinner.set_visible(false);
        spinner.set_valign(gtk::Align::Center);
        search_row.append(&entry);
        search_row.append(&authors_btn);
        search_row.append(&search_btn);
        search_row.append(&spinner);
        content.append(&search_row);
        let status = make_label("Название, @автор или ссылка на macOSicons", &["dim-label"]);
        content.append(&status);
        let chips = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let chips_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .build();
        chips_scroll.set_child(Some(&chips));
        content.append(&chips_scroll);
        let flow = gtk::FlowBox::new();
        flow.set_max_children_per_line(5);
        flow.set_min_children_per_line(1);
        flow.set_selection_mode(gtk::SelectionMode::None);
        flow.set_homogeneous(true);
        flow.set_row_spacing(8);
        flow.set_column_spacing(8);
        content.append(&scrolled(&flow));
        let dialog = Rc::new(CatalogDialog {
            ui: ui.clone(),
            window: window.clone(),
            entry: entry.clone(),
            status,
            spinner,
            chips,
            flow,
            hits: RefCell::new(Vec::new()),
            filter: RefCell::new(None),
            preview_images: RefCell::new(Vec::new()),
            generation: std::cell::Cell::new(0),
        });
        let authors_popover = gtk::Popover::new();
        let authors_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        authors_box.set_margin_top(6);
        authors_box.set_margin_bottom(6);
        authors_box.set_margin_start(6);
        authors_box.set_margin_end(6);
        for (name, count) in crate::catalog::authors() {
            let author = name.to_owned();
            let button = gtk::Button::with_label(&format!("@{author} · {count}"));
            button.add_css_class("flat");
            let dialog = dialog.clone();
            let popover = authors_popover.clone();
            button.connect_clicked(move |_| {
                dialog.entry.set_text(&format!("@{author}"));
                popover.popdown();
                dialog.search();
            });
            authors_box.append(&button);
        }
        let authors_scroll = scrolled(&authors_box);
        authors_scroll.set_size_request(280, 340);
        authors_popover.set_child(Some(&authors_scroll));
        authors_btn.set_popover(Some(&authors_popover));
        let target = dialog.clone();
        search_btn.connect_clicked(move |_| target.search());
        let target = dialog.clone();
        entry.connect_activate(move |_| target.search());
        window.present();
        dialog.search();
    }

    fn search(self: &Rc<Self>) {
        let mut query = self.entry.text().trim().to_owned();
        if query.chars().count() < 2 {
            if let Some(app) = self.ui.inner.borrow().selected() {
                query = app.name;
            }
        }
        if query.chars().count() < 2 {
            self.status.set_text("Введите название");
            return;
        }
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        self.status.set_text("Поиск…");
        self.spinner.set_visible(true);
        self.spinner.start();
        let paths = self.ui.inner.borrow().paths.clone();
        let dialog = self.clone();
        spawn(
            move || err(crate::providers::search_all(&query, 60, &paths)),
            move |result| {
                if dialog.generation.get() != generation {
                    return;
                }
                dialog.spinner.stop();
                dialog.spinner.set_visible(false);
                match result {
                    Ok(hits) => {
                        if hits.is_empty() {
                            dialog.status.set_text("Нет результатов");
                        } else {
                            dialog
                                .status
                                .set_text(&format!("Найдено иконок: {}", hits.len()));
                        }
                        *dialog.hits.borrow_mut() = hits;
                        *dialog.filter.borrow_mut() = None;
                        dialog.render_chips();
                        dialog.render_cards();
                        dialog.download_previews(generation);
                    }
                    Err(error) => {
                        dialog.status.set_text(&format!("Ошибка поиска: {error}"));
                    }
                }
            },
        );
    }

    fn render_chips(self: &Rc<Self>) {
        clear_box(&self.chips);
        let providers: Vec<String> = {
            let hits = self.hits.borrow();
            let mut providers = Vec::new();
            for hit in hits.iter() {
                if !providers.contains(&hit.provider) {
                    providers.push(hit.provider.clone());
                }
            }
            providers
        };
        if providers.is_empty() {
            return;
        }
        let all = gtk::ToggleButton::with_label("Все");
        all.add_css_class("chip");
        all.set_active(self.filter.borrow().is_none());
        self.chips.append(&all);
        let dialog = self.clone();
        all.connect_toggled(move |button| {
            if button.is_active() {
                *dialog.filter.borrow_mut() = None;
                dialog.render_cards();
            }
        });
        for provider in providers {
            let button = gtk::ToggleButton::with_label(crate::providers::provider_label(&provider));
            button.add_css_class("chip");
            button.set_group(Some(&all));
            button.set_active(self.filter.borrow().as_deref() == Some(provider.as_str()));
            self.chips.append(&button);
            let dialog = self.clone();
            button.connect_toggled(move |button| {
                if button.is_active() {
                    *dialog.filter.borrow_mut() = Some(provider.clone());
                    dialog.render_cards();
                }
            });
        }
    }

    fn render_cards(self: &Rc<Self>) {
        clear_flow(&self.flow);
        self.preview_images.borrow_mut().clear();
        let filter = self.filter.borrow().clone();
        let hits: Vec<crate::providers::Hit> = self
            .hits
            .borrow()
            .iter()
            .filter(|hit| filter.as_deref().is_none_or(|value| value == hit.provider))
            .cloned()
            .collect();
        let paths = self.ui.inner.borrow().paths.clone();
        for hit in hits {
            let button = gtk::Button::new();
            button.add_css_class("icon-card");
            let label = crate::providers::provider_label(&hit.provider);
            button.set_tooltip_text(Some(if hit.subtitle.is_empty() {
                label
            } else {
                &hit.subtitle
            }));
            let column = gtk::Box::new(gtk::Orientation::Vertical, 6);
            let image = gtk::Image::builder().pixel_size(72).build();
            image.set_halign(gtk::Align::Center);
            let cached = if hit.preview_url.is_empty() {
                None
            } else {
                let path = core::download_path(&hit.preview_url, &paths);
                path.is_file().then_some(path)
            };
            match cached {
                Some(path) => image.set_from_file(Some(&path)),
                None => image.set_icon_name(Some("image-missing-symbolic")),
            }
            self.preview_images
                .borrow_mut()
                .push((hit.download_url.clone(), image.clone()));
            column.append(&image);
            let title = ellipsized_label(&hit.title, &["app-name"], 18);
            title.set_xalign(0.5);
            column.append(&title);
            let badge_text = if hit.provider == "macosicons" && !hit.subtitle.is_empty() {
                hit.subtitle.as_str()
            } else {
                label
            };
            let badge = make_label(badge_text, &["provider-badge"]);
            badge.set_halign(gtk::Align::Center);
            column.append(&badge);
            button.set_child(Some(&column));
            let dialog = self.clone();
            button.connect_clicked(move |_| dialog.pick(hit.clone()));
            self.flow.insert(&button, -1);
        }
    }

    fn download_previews(self: &Rc<Self>, generation: u64) {
        let jobs: Vec<(String, String)> = self
            .hits
            .borrow()
            .iter()
            .filter(|hit| !hit.preview_url.is_empty())
            .take(24)
            .map(|hit| (hit.download_url.clone(), hit.preview_url.clone()))
            .collect();
        for (download_url, preview_url) in jobs {
            let paths = self.ui.inner.borrow().paths.clone();
            let dialog = self.clone();
            spawn(
                move || core::download_url(&preview_url, &paths).ok(),
                move |path| {
                    if dialog.generation.get() != generation {
                        return;
                    }
                    if let Some(path) = path {
                        for (key, image) in dialog.preview_images.borrow().iter() {
                            if *key == download_url {
                                image.set_from_file(Some(&path));
                            }
                        }
                    }
                },
            );
        }
    }

    fn pick(self: &Rc<Self>, hit: crate::providers::Hit) {
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        self.status.set_text("Загрузка…");
        self.spinner.set_visible(true);
        self.spinner.start();
        let paths = self.ui.inner.borrow().paths.clone();
        let title = hit.title.clone();
        let source = crate::providers::provider_label(&hit.provider).to_owned();
        let author = if hit.provider == "macosicons" {
            hit.subtitle
                .trim()
                .trim_start_matches('@')
                .trim()
                .to_owned()
        } else {
            String::new()
        };
        let dialog = self.clone();
        spawn(
            move || err(crate::providers::download_hit(&hit, &paths)),
            move |result| {
                if dialog.generation.get() != generation {
                    return;
                }
                dialog.spinner.stop();
                dialog.spinner.set_visible(false);
                match result {
                    Ok(path) => {
                        let path_text = path.to_string_lossy().into_owned();
                        dialog.ui.inner.borrow_mut().online_hit = Some(OnlineHit {
                            path: path_text.clone(),
                            title: title.clone(),
                            source,
                            author,
                        });
                        dialog.ui.icon_entry.set_text(&path_text);
                        dialog.window.close();
                        let ui = dialog.ui.clone();
                        ui.toast(&ui, &format!("Выбрано: {title}"));
                    }
                    Err(error) => {
                        dialog.status.set_text("Не удалось загрузить иконку");
                        let ui = dialog.ui.clone();
                        ui.toast(&ui, &format!("Ошибка загрузки: {error}"));
                    }
                }
            },
        );
    }
}

struct NeighboursDialog {
    ui: Shared,
    window: gtk::Window,
    strip: gtk::Box,
    status: gtk::Label,
    checked: RefCell<IdSet>,
    apps: Vec<GuiApp>,
    selected: GuiApp,
}

impl NeighboursDialog {
    fn open(ui: &Shared, selected: GuiApp) {
        let (apps, pins, choice, effect) = {
            let inner = ui.inner.borrow();
            (
                inner.all_apps.clone(),
                inner.pins.clone(),
                inner.neighbour_choice.clone(),
                inner.effect.clone(),
            )
        };
        let studio_apps: Vec<studio::StudioApp> = apps.iter().map(studio_app).collect();
        let checked: IdSet = match &choice {
            Some(choice) => choice
                .iter()
                .filter(|id| {
                    apps.iter().any(|app| app.app_id.eq_ignore_ascii_case(id))
                        && !id.eq_ignore_ascii_case(&selected.app_id)
                })
                .cloned()
                .collect(),
            None => studio::neighbours(&studio_apps, &studio_app(&selected), None, &pins)
                .into_iter()
                .map(|app| app.app_id)
                .filter(|id| !id.eq_ignore_ascii_case(&selected.app_id))
                .collect(),
        };
        let (window, content) = dialog_window(
            &ui.window.clone().upcast::<gtk::Window>(),
            "Соседи в предпросмотре",
            640,
            620,
        );
        content.append(&make_label(&selected.name, &["title-3"]));
        let strip = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        strip.add_css_class("dock-preview");
        strip.add_css_class("dock-dark");
        strip.set_halign(gtk::Align::Center);
        content.append(&strip);
        let status = make_label("", &["dim-label"]);
        content.append(&status);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
        content.append(&scrolled(&list));
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.set_halign(gtk::Align::End);
        let automatic_btn = gtk::Button::with_label("Автоматически");
        let cancel_btn = gtk::Button::with_label("Отмена");
        let show_btn = gtk::Button::with_label("Показать");
        show_btn.add_css_class("suggested-action");
        footer.append(&automatic_btn);
        footer.append(&cancel_btn);
        footer.append(&show_btn);
        content.append(&footer);
        let dialog = Rc::new(NeighboursDialog {
            ui: ui.clone(),
            window: window.clone(),
            strip,
            status,
            checked: RefCell::new(checked),
            apps: apps.clone(),
            selected: selected.clone(),
        });
        for app in apps
            .iter()
            .filter(|app| !app.app_id.eq_ignore_ascii_case(&selected.app_id))
        {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.append(&icon_image(&app.display_icon(), 32, effect.as_ref()));
            let check = gtk::CheckButton::with_label(&app.name);
            check.set_hexpand(true);
            check.set_active(dialog.checked.borrow().contains(&app.app_id));
            row.append(&check);
            row.append(&ellipsized_label(
                &app.app_id,
                &["dim-label", "caption"],
                24,
            ));
            list.append(&row);
            let dialog = dialog.clone();
            let app_id = app.app_id.clone();
            check.connect_toggled(move |button| {
                if button.is_active() {
                    if dialog.checked.borrow().len() >= 6
                        && !dialog.checked.borrow().contains(&app_id)
                    {
                        button.set_active(false);
                        dialog
                            .status
                            .set_text("Можно выбрать не больше шести соседей");
                        return;
                    }
                    dialog.checked.borrow_mut().insert(app_id.clone());
                } else {
                    dialog.checked.borrow_mut().remove(&app_id);
                }
                dialog.render_strip();
            });
        }
        let target = dialog.clone();
        automatic_btn.connect_clicked(move |_| {
            target.ui.inner.borrow_mut().neighbour_choice = None;
            target.ui.update_neighbours();
            target.window.close();
        });
        let target = dialog.clone();
        cancel_btn.connect_clicked(move |_| target.window.close());
        let target = dialog.clone();
        show_btn.connect_clicked(move |_| {
            target.ui.inner.borrow_mut().neighbour_choice = Some(target.checked.borrow().clone());
            target.ui.update_neighbours();
            target.window.close();
        });
        dialog.render_strip();
        window.present();
    }

    fn render_strip(self: &Rc<Self>) {
        clear_box(&self.strip);
        let checked = self.checked.borrow().clone();
        self.status
            .set_text(&format!("Соседи: {} из 6", checked.len()));
        let pins = self.ui.inner.borrow().pins.clone();
        let effect = self.ui.inner.borrow().effect.clone();
        let frame = self.ui.inner.borrow().source_frame.clone();
        let studio_apps: Vec<studio::StudioApp> = self.apps.iter().map(studio_app).collect();
        let neighbours = studio::neighbours(
            &studio_apps,
            &studio_app(&self.selected),
            Some(&checked),
            &pins,
        );
        for neighbour in neighbours {
            let is_selected = neighbour.app_id.eq_ignore_ascii_case(&self.selected.app_id);
            let wrapper = gtk::Box::new(gtk::Orientation::Vertical, 4);
            if is_selected {
                wrapper.add_css_class("active-sample");
            }
            let image = gtk::Image::builder().pixel_size(44).build();
            image.set_halign(gtk::Align::Center);
            let mut shown = false;
            if is_selected {
                if let Some(frame) = &frame {
                    if let Ok(canvas) = studio::scaled_canvas_side(frame, self.ui.scale.value(), 88)
                    {
                        show_frame(&image, &canvas, effect.as_ref());
                        shown = true;
                    }
                }
            }
            if !shown {
                show_icon(&image, &neighbour.icon, effect.as_ref());
            }
            wrapper.append(&image);
            let label = ellipsized_label(&neighbour.name, &["caption"], 12);
            label.set_xalign(0.5);
            wrapper.append(&label);
            self.strip.append(&wrapper);
        }
    }
}

fn hex_rgb(color: &str) -> (f64, f64, f64) {
    let parse = |range: std::ops::Range<usize>| {
        color
            .get(range)
            .and_then(|part| u8::from_str_radix(part, 16).ok())
            .unwrap_or(0) as f64
            / 255.0
    };
    if color.len() == 7 && color.starts_with('#') {
        (parse(1..3), parse(3..5), parse(5..7))
    } else {
        (0.0, 0.0, 0.0)
    }
}

fn rgb_hex(red: f64, green: f64, blue: f64) -> String {
    let byte = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02X}{:02X}{:02X}", byte(red), byte(green), byte(blue))
}

fn midpoint(first: &str, second: &str) -> String {
    let a = hex_rgb(first);
    let b = hex_rgb(second);
    rgb_hex((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0, (a.2 + b.2) / 2.0)
}

struct PaletteDialog {
    ui: Shared,
    window: gtk::Window,
    colors: Rc<RefCell<Vec<String>>>,
    swatches: gtk::Box,
    strip: gtk::DrawingArea,
    samples: gtk::Box,
    sample_values: Vec<String>,
    target_switches: Vec<(String, gtk::Switch)>,
    discrete: gtk::Switch,
    wallpaper: gtk::Switch,
    accent: Option<String>,
    add_btn: gtk::Button,
    remove_btn: gtk::Button,
    flip_btn: gtk::Button,
    status: gtk::Label,
    apply_btn: gtk::Button,
}

impl PaletteDialog {
    fn open(ui: &Shared) {
        let paths = ui.inner.borrow().paths.clone();
        let state = match palette::current_state(&paths) {
            Ok(state) => state,
            Err(error) => {
                ui.toast(ui, &format!("Не удалось открыть настройки: {error}"));
                return;
            }
        };
        let colors = Rc::new(RefCell::new(state.colors.clone()));
        let accent = palette::wallpaper_accent(&paths);
        let mut sample_values: Vec<String> = Vec::new();
        {
            let inner = ui.inner.borrow();
            if let Some(selected) = inner.selected() {
                sample_values.push(selected.display_icon());
            }
            for app in inner.all_apps.iter() {
                let value = app.display_icon();
                if !value.is_empty() && !sample_values.contains(&value) {
                    sample_values.push(value);
                }
                if sample_values.len() >= 5 {
                    break;
                }
            }
        }
        for fallback in [
            "iconize",
            "discord",
            "steam",
            "folder",
            "utilities-terminal",
        ] {
            if sample_values.len() >= 5 {
                break;
            }
            sample_values.push(fallback.to_owned());
        }
        let (window, content) = dialog_window(
            &ui.window.clone().upcast::<gtk::Window>(),
            "Палитра иконок",
            560,
            700,
        );
        let targets_header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let targets_title = make_label("Где применять", &["heading"]);
        targets_title.set_hexpand(true);
        let select_all_btn = gtk::Button::with_label("Выбрать всё / отключить всё");
        select_all_btn.add_css_class("flat");
        targets_header.append(&targets_title);
        targets_header.append(&select_all_btn);
        content.append(&targets_header);
        let mut target_switches: Vec<(String, gtk::Switch)> = Vec::new();
        for target in palette::targets(&paths) {
            let active = state.target(target.key).unwrap_or(false);
            let available = palette::available(&target.path);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.add_css_class("library-card");
            let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
            text.set_hexpand(true);
            text.append(&make_label(target.label, &["app-name"]));
            let subtitle = if !available && !active {
                "Не найден модуль оболочки"
            } else if target.key == "panel" {
                "Все текущие и новые виджеты панели"
            } else {
                ""
            };
            if !subtitle.is_empty() {
                text.append(&make_label(subtitle, &["dim-label", "caption"]));
            }
            let switch = gtk::Switch::builder()
                .active(active)
                .valign(gtk::Align::Center)
                .build();
            switch.set_sensitive(available || active);
            row.append(&text);
            row.append(&switch);
            content.append(&row);
            target_switches.push((target.key.to_owned(), switch));
        }
        let wallpaper = gtk::Switch::builder()
            .active(state.wallpaper)
            .valign(gtk::Align::Center)
            .build();
        let wallpaper_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        wallpaper_row.add_css_class("library-card");
        let wallpaper_text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        wallpaper_text.set_hexpand(true);
        wallpaper_text.append(&make_label("Акцент от обоев", &["app-name"]));
        wallpaper_text.append(&make_label(
            &match &accent {
                Some(accent) => format!("Первый цвет · {accent} · Ryoku"),
                None => "Ожидается цвет Ryoku".to_owned(),
            },
            &["dim-label", "caption"],
        ));
        wallpaper_row.append(&wallpaper_text);
        wallpaper_row.append(&wallpaper);
        content.append(&wallpaper_row);
        let colors_header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let colors_title = make_label("От теней к свету", &["heading"]);
        colors_title.set_hexpand(true);
        colors_header.append(&colors_title);
        let presets_btn = gtk::MenuButton::builder().label("Готовые палитры").build();
        colors_header.append(&presets_btn);
        content.append(&colors_header);
        let strip = gtk::DrawingArea::new();
        strip.set_content_height(14);
        strip.set_hexpand(true);
        content.append(&strip);
        let swatches = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        swatches.set_halign(gtk::Align::Center);
        content.append(&swatches);
        let color_actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        color_actions.set_halign(gtk::Align::Center);
        let remove_btn = icon_button("list-remove-symbolic", "Убрать последний цвет");
        let add_btn = icon_button("list-add-symbolic", "Добавить цвет");
        let flip_btn = icon_button("object-flip-horizontal-symbolic", "Перевернуть палитру");
        color_actions.append(&remove_btn);
        color_actions.append(&add_btn);
        color_actions.append(&flip_btn);
        content.append(&color_actions);
        let discrete = gtk::Switch::builder()
            .active(state.discrete)
            .valign(gtk::Align::Center)
            .build();
        let discrete_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        discrete_row.add_css_class("library-card");
        let discrete_text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        discrete_text.set_hexpand(true);
        discrete_text.append(&make_label("Только выбранные цвета", &["app-name"]));
        discrete_text.append(&make_label(
            "Сплошные цвета со сглаженными краями",
            &["dim-label", "caption"],
        ));
        discrete_row.append(&discrete_text);
        discrete_row.append(&discrete);
        content.append(&discrete_row);
        content.append(&make_label("Предпросмотр", &["heading"]));
        let samples = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        samples.set_halign(gtk::Align::Center);
        content.append(&samples);
        let status = make_label("", &["dim-label"]);
        status.set_wrap(true);
        content.append(&status);
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.set_halign(gtk::Align::End);
        let cancel_btn = gtk::Button::with_label("Отмена");
        let apply_btn = gtk::Button::with_label("Применить");
        apply_btn.add_css_class("suggested-action");
        footer.append(&cancel_btn);
        footer.append(&apply_btn);
        content.append(&footer);
        let dialog = Rc::new(PaletteDialog {
            ui: ui.clone(),
            window: window.clone(),
            colors: colors.clone(),
            swatches,
            strip: strip.clone(),
            samples,
            sample_values,
            target_switches,
            discrete: discrete.clone(),
            wallpaper: wallpaper.clone(),
            accent: accent.clone(),
            add_btn: add_btn.clone(),
            remove_btn: remove_btn.clone(),
            flip_btn: flip_btn.clone(),
            status,
            apply_btn: apply_btn.clone(),
        });
        let strip_colors = colors.clone();
        let strip_discrete = discrete.clone();
        let strip_wallpaper = wallpaper.clone();
        let strip_accent = accent.clone();
        strip.set_draw_func(move |_, cr, width, height| {
            let effective = palette::effective_colors(
                &strip_colors.borrow(),
                strip_wallpaper.is_active(),
                strip_accent.as_deref(),
            );
            if effective.is_empty() || width <= 0 {
                return;
            }
            let steps = if strip_discrete.is_active() {
                effective.len()
            } else {
                64
            };
            for step in 0..steps {
                let position = if steps <= 1 {
                    0.0
                } else {
                    step as f64 / (steps - 1) as f64
                };
                let scaled = position * (effective.len() - 1) as f64;
                let index = (scaled.floor() as usize).min(effective.len() - 1);
                let next = (index + 1).min(effective.len() - 1);
                let fraction = if strip_discrete.is_active() {
                    0.0
                } else {
                    scaled - index as f64
                };
                let first = hex_rgb(&effective[index]);
                let second = hex_rgb(&effective[next]);
                cr.set_source_rgb(
                    first.0 + (second.0 - first.0) * fraction,
                    first.1 + (second.1 - first.1) * fraction,
                    first.2 + (second.2 - first.2) * fraction,
                );
                let x = width as f64 * step as f64 / steps as f64;
                let segment = width as f64 / steps as f64 + 1.0;
                cr.rectangle(x, 0.0, segment, height as f64);
                let _ = cr.fill();
            }
        });
        let target = dialog.clone();
        select_all_btn.connect_clicked(move |_| {
            let enable = target
                .target_switches
                .iter()
                .any(|(_, switch)| switch.is_sensitive() && !switch.is_active());
            for (_, switch) in target.target_switches.iter() {
                if switch.is_sensitive() {
                    switch.set_active(enable);
                }
            }
        });
        let presets_popover = gtk::Popover::new();
        let presets_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        presets_box.set_margin_top(6);
        presets_box.set_margin_bottom(6);
        presets_box.set_margin_start(6);
        presets_box.set_margin_end(6);
        for (name, preset) in palette::PRESETS {
            let button = gtk::Button::with_label(name);
            button.add_css_class("flat");
            let preset: Vec<String> = preset.iter().map(|color| (*color).to_owned()).collect();
            let target = dialog.clone();
            let popover = presets_popover.clone();
            button.connect_clicked(move |_| {
                *target.colors.borrow_mut() = preset.clone();
                popover.popdown();
                target.render_swatches();
                target.render_samples();
            });
            presets_box.append(&button);
        }
        presets_popover.set_child(Some(&presets_box));
        presets_btn.set_popover(Some(&presets_popover));
        let target = dialog.clone();
        add_btn.connect_clicked(move |_| {
            let mut colors = target.colors.borrow_mut();
            if colors.len() < 5 && colors.len() >= 2 {
                let middle = midpoint(&colors[colors.len() - 2], &colors[colors.len() - 1]);
                let index = colors.len() - 1;
                colors.insert(index, middle);
                drop(colors);
                target.render_swatches();
                target.render_samples();
            }
        });
        let target = dialog.clone();
        remove_btn.connect_clicked(move |_| {
            let mut colors = target.colors.borrow_mut();
            if colors.len() > 2 {
                colors.pop();
                drop(colors);
                target.render_swatches();
                target.render_samples();
            }
        });
        let target = dialog.clone();
        flip_btn.connect_clicked(move |_| {
            if !target.wallpaper.is_active() {
                target.colors.borrow_mut().reverse();
                target.render_swatches();
                target.render_samples();
            }
        });
        let target = dialog.clone();
        discrete.connect_active_notify(move |_| {
            target.strip.queue_draw();
            target.render_samples();
        });
        let target = dialog.clone();
        wallpaper.connect_active_notify(move |_| {
            target.render_swatches();
            target.render_samples();
        });
        let target = dialog.clone();
        cancel_btn.connect_clicked(move |_| target.window.close());
        let target = dialog.clone();
        apply_btn.connect_clicked(move |_| target.apply());
        dialog.render_swatches();
        dialog.render_samples();
        window.present();
    }

    fn effective(&self) -> Vec<String> {
        palette::effective_colors(
            &self.colors.borrow(),
            self.wallpaper.is_active(),
            self.accent.as_deref(),
        )
    }

    fn render_swatches(self: &Rc<Self>) {
        clear_box(&self.swatches);
        let effective = self.effective();
        let count = self.colors.borrow().len();
        self.add_btn.set_sensitive(count < 5);
        self.remove_btn.set_sensitive(count > 2);
        self.flip_btn.set_sensitive(!self.wallpaper.is_active());
        for (index, color) in effective.into_iter().enumerate() {
            let button = gtk::ColorButton::new();
            let (red, green, blue) = hex_rgb(&color);
            button.set_rgba(&gdk::RGBA::new(red as f32, green as f32, blue as f32, 1.0));
            button.set_use_alpha(false);
            button.set_tooltip_text(Some(&color));
            if index == 0 && self.wallpaper.is_active() && self.accent.is_some() {
                button.set_sensitive(false);
            }
            let dialog = self.clone();
            button.connect_color_set(move |button| {
                if index == 0 && dialog.wallpaper.is_active() && dialog.accent.is_some() {
                    return;
                }
                let rgba = button.rgba();
                let value = rgb_hex(rgba.red() as f64, rgba.green() as f64, rgba.blue() as f64);
                if let Some(slot) = dialog.colors.borrow_mut().get_mut(index) {
                    *slot = value;
                }
                dialog.strip.queue_draw();
                dialog.render_samples();
            });
            self.swatches.append(&button);
        }
        self.strip.queue_draw();
    }

    fn render_samples(&self) {
        clear_box(&self.samples);
        let effect = studio::PaletteEffect {
            colors: self.effective(),
            discrete: self.discrete.is_active(),
        };
        for value in self.sample_values.iter() {
            let tile = gtk::Box::new(gtk::Orientation::Vertical, 0);
            tile.add_css_class("mini-tile");
            tile.append(&icon_image(value, 48, Some(&effect)));
            self.samples.append(&tile);
        }
    }

    fn apply(self: &Rc<Self>) {
        let target_enabled = |key: &str| {
            self.target_switches
                .iter()
                .any(|(name, switch)| name == key && switch.is_active())
        };
        let state = palette::PaletteState {
            colors: self.colors.borrow().clone(),
            discrete: self.discrete.is_active(),
            wallpaper: self.wallpaper.is_active(),
            dock: target_enabled("dock"),
            tray: target_enabled("tray"),
            panel: target_enabled("panel"),
        };
        let any_target = state.dock || state.tray || state.panel;
        let tray_enabled = state.tray;
        self.apply_btn.set_sensitive(false);
        self.status.set_text("Применяю…");
        let paths = self.ui.inner.borrow().paths.clone();
        let dialog = self.clone();
        spawn(
            move || {
                err(palette::apply(&paths, &state))?;
                if tray_enabled && tray::status(&paths).supported {
                    err(tray::install(&paths)).map_err(|error| {
                        format!("Палитра сохранена, но трей требует ремонта: {error}")
                    })?;
                }
                Ok::<bool, String>(any_target)
            },
            move |result| {
                let ui = dialog.ui.clone();
                match result {
                    Ok(enabled) => {
                        dialog.window.close();
                        ui.refresh(&ui, true);
                        ui.update_tray_status(&ui);
                        ui.toast(
                            &ui,
                            if enabled {
                                "Палитра применена"
                            } else {
                                "Палитра выключена"
                            },
                        );
                    }
                    Err(error) => {
                        dialog.apply_btn.set_sensitive(true);
                        dialog.status.set_text(&error);
                        ui.refresh(&ui, false);
                    }
                }
            },
        );
    }
}

fn after_library_change<T>(
    paths: &Paths,
    operation: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let before = core::load_config(paths).ok();
    let value = operation()?;
    let after = core::load_config(paths).ok();
    if let (Some(before), Some(after)) = (before, after) {
        let dock_changed = ["overrides", "sources", "scales"]
            .iter()
            .any(|section| before.value(section) != after.value(section));
        let tray_changed = ["trayIcons", "tray"]
            .iter()
            .any(|section| before.value(section) != after.value(section));
        if tray_changed && tray::status(paths).supported {
            err(tray::install(paths)).map_err(|error| {
                format!("Изменения сохранены, но трей требует ремонта: {error}")
            })?;
        }
        if dock_changed {
            err(palette::ensure_dock(paths))
                .map_err(|error| format!("Изменения сохранены, но док не обновлён: {error}"))?;
        }
    }
    Ok(value)
}

fn kind_label(kind: &str) -> &'static str {
    if kind == "tray" {
        "Трей"
    } else {
        "Док"
    }
}

fn pack_entry_row(
    entry: &library::PackEntryDetail,
    effect: Option<&studio::PaletteEffect>,
    check: Option<&gtk::CheckButton>,
) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.add_css_class("library-card");
    let image = match &entry.image_path {
        Some(path) => icon_image(&path.to_string_lossy(), 48, effect),
        None => icon_image("", 48, effect),
    };
    row.append(&image);
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    text.append(&ellipsized_label(&entry.name, &["app-name"], 28));
    text.append(&ellipsized_label(
        &entry.app_id,
        &["dim-label", "caption", "mono"],
        32,
    ));
    text.append(&make_label(
        &format!("{} · {:.0} %", kind_label(&entry.kind), entry.scale * 100.0),
        &["dim-label", "caption"],
    ));
    row.append(&text);
    if let Some(check) = check {
        row.append(check);
    }
    row
}

fn query_matches(haystacks: &[&str], query: &str) -> bool {
    let joined = studio::casefold(&haystacks.join(" "));
    studio::casefold(query)
        .split_whitespace()
        .all(|word| joined.contains(word))
}

type PackCandidates = Vec<(String, String)>;
type PackChoice = (usize, String, PackCandidates, gtk::DropDown);

struct LibraryDialog {
    ui: Shared,
    window: gtk::Window,
    status: gtk::Label,
    packs_search: gtk::SearchEntry,
    packs_list: gtk::Box,
    pack_name: gtk::Entry,
    packs_data: RefCell<Vec<library::PackDetail>>,
    favorites_search: gtk::SearchEntry,
    favorites_list: gtk::Box,
    favorites_data: RefCell<Vec<library::FavoriteDetail>>,
    history_search: gtk::SearchEntry,
    history_list: gtk::Box,
    history_data: RefCell<Vec<library::HistoryDetail>>,
    batch_search: gtk::SearchEntry,
    batch_list: gtk::Box,
    batch_status: gtk::Label,
    batch_scale: gtk::Scale,
    batch_normalize: gtk::Switch,
    batch_pack_name: gtk::Entry,
    checked: RefCell<IdSet>,
    selected: Option<GuiApp>,
    apps: Vec<GuiApp>,
    tray_mode: bool,
}

impl LibraryDialog {
    fn open(ui: &Shared, selected: Option<GuiApp>, tray_mode: bool) {
        let apps = ui.inner.borrow().all_apps.clone();
        let (window, content) = dialog_window(
            &ui.window.clone().upcast::<gtk::Window>(),
            "Библиотека",
            720,
            640,
        );
        let status = make_label("", &["dim-label"]);
        status.set_wrap(true);
        content.append(&status);
        let notebook = gtk::Notebook::new();
        notebook.set_vexpand(true);
        content.append(&notebook);
        let packs_page = gtk::Box::new(gtk::Orientation::Vertical, 10);
        packs_page.set_margin_top(12);
        let save_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let pack_name = gtk::Entry::builder()
            .placeholder_text("Название нового набора")
            .hexpand(true)
            .build();
        let save_pack_btn = gtk::Button::with_label("Сохранить текущие");
        let import_pack_btn = gtk::Button::with_label("Импортировать…");
        save_row.append(&pack_name);
        save_row.append(&save_pack_btn);
        save_row.append(&import_pack_btn);
        packs_page.append(&save_row);
        packs_page.append(&make_label(
            "Сохраняются все текущие замены дока и трея",
            &["dim-label", "caption"],
        ));
        let packs_search = gtk::SearchEntry::builder()
            .placeholder_text("Найти набор")
            .build();
        packs_page.append(&packs_search);
        let packs_list = gtk::Box::new(gtk::Orientation::Vertical, 8);
        packs_page.append(&scrolled(&packs_list));
        notebook.append_page(&packs_page, Some(&gtk::Label::new(Some("Наборы"))));
        let favorites_page = gtk::Box::new(gtk::Orientation::Vertical, 10);
        favorites_page.set_margin_top(12);
        let favorites_search = gtk::SearchEntry::builder()
            .placeholder_text("Найти в избранном")
            .build();
        favorites_page.append(&favorites_search);
        let favorites_list = gtk::Box::new(gtk::Orientation::Vertical, 8);
        favorites_page.append(&scrolled(&favorites_list));
        notebook.append_page(&favorites_page, Some(&gtk::Label::new(Some("Избранное"))));
        let history_page = gtk::Box::new(gtk::Orientation::Vertical, 10);
        history_page.set_margin_top(12);
        let history_focus = make_label(
            &match &selected {
                Some(app) => format!(
                    "Для приложения {} · {}",
                    app.name,
                    if tray_mode { "трей" } else { "док" }
                ),
                None => "Приложение не выбрано: доступен весь снимок".to_owned(),
            },
            &["dim-label"],
        );
        history_page.append(&history_focus);
        let history_search = gtk::SearchEntry::builder()
            .placeholder_text("Найти снимок")
            .build();
        history_page.append(&history_search);
        let history_list = gtk::Box::new(gtk::Orientation::Vertical, 8);
        history_page.append(&scrolled(&history_list));
        let undo_btn = gtk::Button::with_label("Отменить последнее изменение");
        undo_btn.set_halign(gtk::Align::End);
        history_page.append(&undo_btn);
        notebook.append_page(&history_page, Some(&gtk::Label::new(Some("История"))));
        let batch_page = gtk::Box::new(gtk::Orientation::Vertical, 10);
        batch_page.set_margin_top(12);
        batch_page.append(&make_label(
            if tray_mode { "Трей" } else { "Док" },
            &["heading"],
        ));
        let batch_search = gtk::SearchEntry::builder()
            .placeholder_text("Найти приложение")
            .build();
        batch_page.append(&batch_search);
        let scale_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        scale_row.append(&make_label("Размер", &["heading"]));
        let batch_scale = gtk::Scale::with_range(
            gtk::Orientation::Horizontal,
            core::MIN_SCALE,
            core::MAX_SCALE,
            0.05,
        );
        batch_scale.set_digits(2);
        batch_scale.set_draw_value(false);
        batch_scale.set_value(1.0);
        batch_scale.set_hexpand(true);
        let batch_scale_label = make_label("100 %", &["scale-value"]);
        scale_row.append(&batch_scale);
        scale_row.append(&batch_scale_label);
        batch_page.append(&scale_row);
        let normalize_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let normalize_label = make_label("Убрать прозрачные поля", &["app-name"]);
        normalize_label.set_hexpand(true);
        let batch_normalize = gtk::Switch::builder().valign(gtk::Align::Center).build();
        normalize_row.append(&normalize_label);
        normalize_row.append(&batch_normalize);
        batch_page.append(&normalize_row);
        let batch_status = make_label("Выбрано: 0", &["dim-label"]);
        batch_page.append(&batch_status);
        let batch_list = gtk::Box::new(gtk::Orientation::Vertical, 4);
        batch_page.append(&scrolled(&batch_list));
        let batch_save_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let batch_pack_name = gtk::Entry::builder()
            .placeholder_text("Название набора из отмеченных")
            .hexpand(true)
            .build();
        let batch_save_btn = gtk::Button::with_label("Сохранить в набор…");
        batch_save_row.append(&batch_pack_name);
        batch_save_row.append(&batch_save_btn);
        batch_page.append(&batch_save_row);
        let batch_footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        batch_footer.set_halign(gtk::Align::End);
        let batch_reset_btn = gtk::Button::with_label("Сбросить…");
        let batch_apply_btn = gtk::Button::with_label("Применить");
        batch_apply_btn.add_css_class("suggested-action");
        batch_footer.append(&batch_reset_btn);
        batch_footer.append(&batch_apply_btn);
        batch_page.append(&batch_footer);
        notebook.append_page(&batch_page, Some(&gtk::Label::new(Some("Массово"))));
        let dialog = Rc::new(LibraryDialog {
            ui: ui.clone(),
            window: window.clone(),
            status,
            packs_search: packs_search.clone(),
            packs_list,
            pack_name: pack_name.clone(),
            packs_data: RefCell::new(Vec::new()),
            favorites_search: favorites_search.clone(),
            favorites_list,
            favorites_data: RefCell::new(Vec::new()),
            history_search: history_search.clone(),
            history_list,
            history_data: RefCell::new(Vec::new()),
            batch_search: batch_search.clone(),
            batch_list,
            batch_status,
            batch_scale: batch_scale.clone(),
            batch_normalize,
            batch_pack_name: batch_pack_name.clone(),
            checked: RefCell::new(IdSet::new()),
            selected,
            apps,
            tray_mode,
        });
        let target = dialog.clone();
        save_pack_btn.connect_clicked(move |_| target.save_pack());
        let target = dialog.clone();
        import_pack_btn.connect_clicked(move |_| target.import_pack());
        let target = dialog.clone();
        packs_search.connect_search_changed(move |_| target.render_packs());
        let target = dialog.clone();
        favorites_search.connect_search_changed(move |_| target.render_favorites());
        let target = dialog.clone();
        history_search.connect_search_changed(move |_| target.render_history());
        let target = dialog.clone();
        undo_btn.connect_clicked(move |_| target.undo());
        let target = dialog.clone();
        batch_search.connect_search_changed(move |_| target.render_batch());
        batch_scale.connect_value_changed(move |scale| {
            batch_scale_label.set_text(&format!("{:.0} %", scale.value() * 100.0));
        });
        let target = dialog.clone();
        batch_apply_btn.connect_clicked(move |_| target.run_batch(false));
        let target = dialog.clone();
        batch_reset_btn.connect_clicked(move |_| target.confirm_batch_reset());
        let target = dialog.clone();
        batch_save_btn.connect_clicked(move |_| target.save_batch_pack());
        dialog.render_batch();
        dialog.load();
        window.present();
    }

    fn toast(&self, message: &str) {
        let ui = self.ui.clone();
        ui.toast(&ui, message);
    }

    fn refresh_main(&self) {
        let ui = self.ui.clone();
        ui.refresh(&ui, true);
        ui.update_tray_status(&ui);
    }

    fn load(self: &Rc<Self>) {
        self.status.set_text("Загрузка…");
        let paths = self.ui.inner.borrow().paths.clone();
        let dialog = self.clone();
        spawn(
            move || {
                (
                    err(library::pack_details(&paths)),
                    err(library::favorites_detailed(&paths)),
                    err(library::history_details(&paths)),
                )
            },
            move |(packs, favorites, history)| {
                let mut errors: Vec<String> = Vec::new();
                match packs {
                    Ok(packs) => *dialog.packs_data.borrow_mut() = packs,
                    Err(error) => errors.push(error),
                }
                match favorites {
                    Ok(favorites) => *dialog.favorites_data.borrow_mut() = favorites,
                    Err(error) => errors.push(error),
                }
                match history {
                    Ok(history) => *dialog.history_data.borrow_mut() = history,
                    Err(error) => errors.push(error),
                }
                dialog.status.set_text(&errors.join(" · "));
                dialog.render_packs();
                dialog.render_favorites();
                dialog.render_history();
            },
        );
    }

    fn render_packs(self: &Rc<Self>) {
        clear_box(&self.packs_list);
        let query = self.packs_search.text().to_string();
        let packs: Vec<library::PackDetail> = self
            .packs_data
            .borrow()
            .iter()
            .filter(|pack| pack.matches_search(&query))
            .cloned()
            .collect();
        if packs.is_empty() {
            self.packs_list.append(&make_label(
                if query.trim().is_empty() {
                    "Наборов пока нет. Сохраните текущие замены или импортируйте файл .iconize."
                } else {
                    "Ничего не найдено"
                },
                &["dim-label"],
            ));
            return;
        }
        for pack in packs {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.add_css_class("library-card");
            let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
            text.set_hexpand(true);
            text.set_valign(gtk::Align::Center);
            text.append(&ellipsized_label(&pack.name, &["app-name"], 30));
            text.append(&make_label(
                &format!("Иконок: {}", pack.entries.len()),
                &["dim-label", "caption"],
            ));
            row.append(&text);
            let previews = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            previews.set_valign(gtk::Align::Center);
            let effect = self.ui.inner.borrow().effect.clone();
            for entry in pack.entries.iter().take(6) {
                let path_text = entry
                    .image_path
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let image = icon_image(&path_text, 36, effect.as_ref());
                image.set_tooltip_text(Some(&format!(
                    "{}\n{}\n{} · {:.0} %",
                    entry.name,
                    entry.app_id,
                    kind_label(&entry.kind),
                    entry.scale * 100.0
                )));
                previews.append(&image);
            }
            if pack.entries.len() > 6 {
                let more = make_label(
                    &format!("+{}", pack.entries.len() - 6),
                    &["dim-label", "caption"],
                );
                more.set_valign(gtk::Align::Center);
                previews.append(&more);
            }
            row.append(&previews);
            let apply_btn = gtk::Button::with_label("Открыть");
            apply_btn.set_tooltip_text(Some("Выбрать иконки набора"));
            let export_btn = gtk::Button::with_label("Экспортировать…");
            let delete_btn = gtk::Button::with_label("Удалить…");
            row.append(&apply_btn);
            row.append(&export_btn);
            row.append(&delete_btn);
            self.packs_list.append(&row);
            let dialog = self.clone();
            let pack_for_review = pack.clone();
            apply_btn.connect_clicked(move |_| dialog.review_pack(pack_for_review.clone()));
            let dialog = self.clone();
            let name = pack.name.clone();
            export_btn.connect_clicked(move |_| dialog.export_pack(name.clone()));
            let dialog = self.clone();
            let name = pack.name.clone();
            delete_btn.connect_clicked(move |_| dialog.delete_pack(name.clone()));
        }
    }

    fn save_pack(self: &Rc<Self>) {
        let name = self.pack_name.text().trim().to_owned();
        if name.is_empty() {
            self.status.set_text("Введите название набора");
            return;
        }
        let paths = self.ui.inner.borrow().paths.clone();
        let dialog = self.clone();
        spawn(
            move || err(library::save_pack(&paths, &name)),
            move |result| match result {
                Ok(()) => {
                    dialog.pack_name.set_text("");
                    dialog.toast("Набор сохранён");
                    dialog.load();
                }
                Err(error) => dialog.status.set_text(&error),
            },
        );
    }

    fn import_pack(self: &Rc<Self>) {
        let dialog = self.clone();
        choose_file(
            &self.window.clone(),
            "Импортировать набор Iconize",
            false,
            None,
            move |path| {
                let paths = dialog.ui.inner.borrow().paths.clone();
                let review_path = path.clone();
                let dialog = dialog.clone();
                spawn(
                    move || err(library::read_pack_file(&paths, &review_path)),
                    move |result| match result {
                        Ok(detail) => dialog.review_import(path, detail),
                        Err(error) => dialog.status.set_text(&error),
                    },
                );
            },
        );
    }

    fn review_import(self: &Rc<Self>, path: PathBuf, detail: library::PackDetail) {
        let (window, content) = dialog_window(&self.window, "Импортировать набор", 620, 640);
        content.append(&make_label(&detail.name, &["title-3"]));
        content.append(&make_label(
            &format!("Иконок: {}", detail.entries.len()),
            &["dim-label"],
        ));
        let note = make_label(
            "Набор сохранится только после подтверждения. Если название занято, к нему добавится суффикс.",
            &["dim-label", "caption"],
        );
        note.set_wrap(true);
        content.append(&note);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 8);
        content.append(&scrolled(&list));
        let effect = self.ui.inner.borrow().effect.clone();
        if detail.entries.is_empty() {
            list.append(&make_label("В наборе нет иконок", &["dim-label"]));
        }
        for entry in &detail.entries {
            list.append(&pack_entry_row(entry, effect.as_ref(), None));
        }
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.set_halign(gtk::Align::End);
        let cancel_btn = gtk::Button::with_label("Отмена");
        let import_btn = gtk::Button::with_label("Импортировать");
        import_btn.add_css_class("suggested-action");
        footer.append(&cancel_btn);
        footer.append(&import_btn);
        content.append(&footer);
        let cancel_window = window.clone();
        cancel_btn.connect_clicked(move |_| cancel_window.close());
        let dialog = self.clone();
        let review_window = window.clone();
        import_btn.connect_clicked(move |_| {
            review_window.close();
            dialog.confirm_import(path.clone());
        });
        window.present();
    }

    fn confirm_import(self: &Rc<Self>, path: PathBuf) {
        let paths = self.ui.inner.borrow().paths.clone();
        let dialog = self.clone();
        spawn(
            move || err(library::import_pack(&paths, &path)),
            move |result| match result {
                Ok(name) => {
                    dialog.toast(&format!("Импортирован набор: {name}"));
                    dialog.load();
                }
                Err(error) => dialog.status.set_text(&error),
            },
        );
    }

    fn review_pack(self: &Rc<Self>, pack: library::PackDetail) {
        let paths = self.ui.inner.borrow().paths.clone();
        let dialog = self.clone();
        spawn(
            move || {
                let config = core::load_config(&paths).unwrap_or_default();
                let dock = core::list_apps(&paths)
                    .into_iter()
                    .map(|app| (app.app_id, app.name))
                    .collect::<Vec<_>>();
                let status = tray::status(&paths);
                let items = tray::current_items(&paths).unwrap_or_default();
                let tray = tray::live_apps(&items, &config)
                    .into_iter()
                    .filter(|app| {
                        !(status.backend.as_deref() == Some("sni")
                            && app.capability != "replaceable")
                    })
                    .map(|app| (app.app_id, app.name))
                    .collect::<Vec<_>>();
                (dock, tray)
            },
            move |(dock, tray)| dialog.show_pack_review(pack, dock, tray),
        );
    }

    fn show_pack_review(
        self: &Rc<Self>,
        pack: library::PackDetail,
        dock_candidates: PackCandidates,
        tray_candidates: PackCandidates,
    ) {
        let (window, content) =
            dialog_window(&self.window, &format!("Набор «{}»", pack.name), 720, 640);
        content.append(&make_label(&pack.name, &["title-3"]));
        content.append(&make_label(
            &format!("Иконок: {}", pack.entries.len()),
            &["dim-label"],
        ));
        let note = make_label(
            "Каждую иконку можно назначить другому приложению или пропустить.",
            &["dim-label", "caption"],
        );
        note.set_wrap(true);
        content.append(&note);
        let status = make_label("", &["dim-label"]);
        status.set_wrap(true);
        content.append(&status);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 8);
        content.append(&scrolled(&list));
        let effect = self.ui.inner.borrow().effect.clone();
        let mut choices: Vec<PackChoice> = Vec::new();
        if pack.entries.is_empty() {
            status.set_text("В наборе нет иконок");
        }
        for (entry_index, entry) in pack.entries.iter().enumerate() {
            let candidates = if entry.kind == "tray" {
                tray_candidates.clone()
            } else {
                dock_candidates.clone()
            };
            let mut labels = vec!["Пропустить".to_owned()];
            labels.extend(
                candidates
                    .iter()
                    .map(|(app_id, name)| format!("{name} · {app_id}")),
            );
            let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            let dropdown = gtk::DropDown::from_strings(&label_refs);
            dropdown.set_enable_search(true);
            dropdown.set_valign(gtk::Align::Center);
            dropdown.set_size_request(260, -1);
            dropdown.set_tooltip_text(Some("Назначить приложение или пропустить"));
            if let Some(position) = candidates
                .iter()
                .position(|(app_id, _)| app_id.eq_ignore_ascii_case(&entry.app_id))
            {
                dropdown.set_selected((position + 1) as u32);
            }
            let row = pack_entry_row(entry, effect.as_ref(), None);
            row.append(&dropdown);
            list.append(&row);
            choices.push((entry_index, entry.kind.clone(), candidates, dropdown));
        }
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.set_halign(gtk::Align::End);
        let cancel_btn = gtk::Button::with_label("Отмена");
        let apply_btn = gtk::Button::with_label("Применить (0)");
        apply_btn.add_css_class("suggested-action");
        footer.append(&cancel_btn);
        footer.append(&apply_btn);
        content.append(&footer);
        let cancel_window = window.clone();
        cancel_btn.connect_clicked(move |_| cancel_window.close());
        let choices = Rc::new(choices);
        let choices_for_update = choices.clone();
        let apply_btn_for_update = apply_btn.clone();
        let update = Rc::new(move || {
            let count = choices_for_update
                .iter()
                .filter(|(_, _, _, dropdown)| dropdown.selected() > 0)
                .count();
            apply_btn_for_update.set_label(&format!("Применить ({count})"));
            apply_btn_for_update.set_sensitive(count > 0);
        });
        for (_, _, _, dropdown) in choices.iter() {
            let update = update.clone();
            dropdown.connect_selected_notify(move |_| update());
        }
        update();
        let dialog = self.clone();
        let review_window = window.clone();
        let review_status = status.clone();
        let name = pack.name.clone();
        apply_btn.connect_clicked(move |_| {
            let mut assignments: Vec<library::PackAssignment> = Vec::new();
            let mut seen: Vec<(String, String)> = Vec::new();
            for (entry_index, kind, candidates, dropdown) in choices.iter() {
                let selected = dropdown.selected() as usize;
                if selected == 0 {
                    continue;
                }
                let Some((app_id, app_name)) = candidates.get(selected - 1) else {
                    continue;
                };
                let key = (kind.clone(), app_id.to_lowercase());
                if seen.contains(&key) {
                    review_status.set_text("Одно приложение назначено нескольким иконкам");
                    return;
                }
                seen.push(key);
                assignments.push(library::PackAssignment::new(
                    *entry_index,
                    app_id.clone(),
                    app_name.clone(),
                ));
            }
            if assignments.is_empty() {
                review_status.set_text("Выберите хотя бы одну иконку: ничего не применено");
                return;
            }
            review_window.close();
            dialog.apply_pack_mapped(name.clone(), assignments);
        });
        window.present();
    }

    fn apply_pack_mapped(self: &Rc<Self>, name: String, assignments: Vec<library::PackAssignment>) {
        if assignments.is_empty() {
            self.status
                .set_text("Выберите хотя бы одну иконку: ничего не применено");
            return;
        }
        let paths = self.ui.inner.borrow().paths.clone();
        let dialog = self.clone();
        spawn(
            move || {
                after_library_change(&paths, || {
                    err(library::apply_pack_mapped(&paths, &name, &assignments))
                })
            },
            move |result| {
                match result {
                    Ok(0) => dialog.toast("Ничего не применено"),
                    Ok(count) => dialog.toast(&format!("Применено иконок: {count}")),
                    Err(error) => dialog.toast(&error),
                }
                dialog.refresh_main();
                dialog.load();
            },
        );
    }

    fn export_pack(self: &Rc<Self>, name: String) {
        let dialog = self.clone();
        let initial = format!("{}.iconize", sanitize(&name));
        choose_file(
            &self.window.clone(),
            "Экспортировать набор",
            true,
            Some(&initial),
            move |path| {
                let paths = dialog.ui.inner.borrow().paths.clone();
                let dialog = dialog.clone();
                spawn(
                    move || err(library::export_pack(&paths, &name, &path)),
                    move |result| match result {
                        Ok(()) => dialog.toast("Набор экспортирован"),
                        Err(error) => dialog.status.set_text(&error),
                    },
                );
            },
        );
    }

    fn delete_pack(self: &Rc<Self>, name: String) {
        let dialog = self.clone();
        let name_for_delete = name.clone();
        confirm(
            &self.window.clone(),
            "Удалить набор?",
            &name,
            "Удалить",
            move || {
                let paths = dialog.ui.inner.borrow().paths.clone();
                let dialog = dialog.clone();
                spawn(
                    move || err(library::delete_pack(&paths, &name_for_delete)),
                    move |result| match result {
                        Ok(()) => {
                            dialog.toast("Набор удалён");
                            dialog.load();
                        }
                        Err(error) => dialog.status.set_text(&error),
                    },
                );
            },
        );
    }

    fn render_favorites(self: &Rc<Self>) {
        clear_box(&self.favorites_list);
        let query = self.favorites_search.text().to_string();
        let favorites: Vec<library::FavoriteDetail> = self
            .favorites_data
            .borrow()
            .iter()
            .filter(|favorite| {
                query_matches(
                    &[
                        &favorite.title,
                        &favorite.author,
                        &favorite.source,
                        &favorite.path,
                    ],
                    &query,
                )
            })
            .cloned()
            .collect();
        if favorites.is_empty() {
            self.favorites_list.append(&make_label(
                if query.trim().is_empty() {
                    "Избранное пусто. Добавляйте иконки звездой в редакторе."
                } else {
                    "Ничего не найдено"
                },
                &["dim-label"],
            ));
            return;
        }
        let effect = self.ui.inner.borrow().effect.clone();
        let has_selected = self.ui.inner.borrow().selected().is_some();
        for favorite in favorites.into_iter().rev() {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            row.add_css_class("library-card");
            row.append(&icon_image(&favorite.path, 48, effect.as_ref()));
            let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
            text.set_hexpand(true);
            text.set_valign(gtk::Align::Center);
            text.append(&ellipsized_label(&favorite.title, &["app-name"], 30));
            let subtitle = if !favorite.author.is_empty() {
                favorite.author.clone()
            } else if !favorite.source.is_empty() {
                favorite.source.clone()
            } else {
                favorite.path.clone()
            };
            text.append(&ellipsized_label(&subtitle, &["dim-label", "caption"], 36));
            row.append(&text);
            let pick_btn = gtk::Button::with_label("Выбрать");
            pick_btn.set_sensitive(has_selected);
            pick_btn.set_tooltip_text(Some(if has_selected {
                "Подставить в редактор"
            } else {
                "Сначала выберите приложение"
            }));
            let remove_btn = gtk::Button::with_label("Убрать…");
            row.append(&pick_btn);
            row.append(&remove_btn);
            self.favorites_list.append(&row);
            let dialog = self.clone();
            let path = favorite.path.clone();
            pick_btn.connect_clicked(move |_| {
                dialog.ui.icon_entry.set_text(&path);
                dialog.window.close();
            });
            let dialog = self.clone();
            let path = favorite.path.clone();
            let title = favorite.title.clone();
            remove_btn
                .connect_clicked(move |_| dialog.remove_favorite(path.clone(), title.clone()));
        }
    }

    fn remove_favorite(self: &Rc<Self>, path: String, title: String) {
        let dialog = self.clone();
        confirm(
            &self.window.clone(),
            "Убрать из избранного?",
            &title,
            "Убрать",
            move || {
                let paths = dialog.ui.inner.borrow().paths.clone();
                let dialog = dialog.clone();
                spawn(
                    move || err(library::remove_favorite(&paths, &path)),
                    move |result| match result {
                        Ok(()) => {
                            dialog.toast("Убрано из избранного");
                            dialog.load();
                        }
                        Err(error) => dialog.status.set_text(&error),
                    },
                );
            },
        );
    }

    fn render_history(self: &Rc<Self>) {
        clear_box(&self.history_list);
        let query = self.history_search.text().to_string();
        let history: Vec<library::HistoryDetail> = self
            .history_data
            .borrow()
            .iter()
            .filter(|entry| {
                let mut fields = vec![
                    entry.title.as_str(),
                    entry.created_at.as_str(),
                    entry.id.as_str(),
                ];
                fields.extend(entry.entries.iter().map(|app| app.app_id.as_str()));
                query_matches(&fields, &query)
            })
            .cloned()
            .collect();
        if history.is_empty() {
            self.history_list.append(&make_label(
                if query.trim().is_empty() {
                    "История пуста"
                } else {
                    "Ничего не найдено"
                },
                &["dim-label"],
            ));
            return;
        }
        for entry in history {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.add_css_class("library-card");
            let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
            text.set_hexpand(true);
            text.set_valign(gtk::Align::Center);
            text.append(&make_label(
                &entry.created_at.replace('T', " "),
                &["app-name"],
            ));
            text.append(&make_label(&entry.title, &["dim-label", "caption"]));
            if let Some(app) = &self.selected {
                let kind = if self.tray_mode { "tray" } else { "dock" };
                text.append(&make_label(
                    &entry.subtitle_for(kind, &app.app_id),
                    &["dim-label", "caption"],
                ));
            }
            row.append(&text);
            let restore_btn = gtk::Button::with_label("Восстановить весь снимок…");
            row.append(&restore_btn);
            self.history_list.append(&row);
            let dialog = self.clone();
            let id = entry.id.clone();
            let created = entry.created_at.clone();
            restore_btn
                .connect_clicked(move |_| dialog.restore_history(id.clone(), created.clone()));
            if let Some(app) = &self.selected {
                let kind = if self.tray_mode { "tray" } else { "dock" };
                let app_btn = gtk::Button::with_label("Только это приложение");
                row.append(&app_btn);
                let dialog = self.clone();
                let id = entry.id.clone();
                let app_id = app.app_id.clone();
                app_btn.connect_clicked(move |_| {
                    dialog.restore_history_app(id.clone(), kind, app_id.clone())
                });
            }
        }
    }

    fn restore_history_app(self: &Rc<Self>, id: String, kind: &'static str, app_id: String) {
        let paths = self.ui.inner.borrow().paths.clone();
        let dialog = self.clone();
        spawn(
            move || {
                after_library_change(&paths, || {
                    err(library::restore_history_app(&paths, &id, kind, &app_id))
                })
            },
            move |result| {
                match result {
                    Ok(true) => dialog.toast("Иконка возвращена"),
                    Ok(false) => dialog.toast("Уже такое состояние"),
                    Err(error) => dialog.toast(&error),
                }
                dialog.refresh_main();
                dialog.load();
            },
        );
    }

    fn restore_history(self: &Rc<Self>, id: String, created: String) {
        let dialog = self.clone();
        confirm(
            &self.window.clone(),
            "Восстановить весь снимок?",
            &created.replace('T', " "),
            "Восстановить",
            move || {
                let paths = dialog.ui.inner.borrow().paths.clone();
                let dialog = dialog.clone();
                spawn(
                    move || {
                        after_library_change(&paths, || err(library::restore_history(&paths, &id)))
                    },
                    move |result| {
                        match result {
                            Ok(()) => dialog.toast("Снимок восстановлен"),
                            Err(error) => dialog.toast(&error),
                        }
                        dialog.refresh_main();
                        dialog.load();
                    },
                );
            },
        );
    }

    fn undo(self: &Rc<Self>) {
        let paths = self.ui.inner.borrow().paths.clone();
        let dialog = self.clone();
        spawn(
            move || after_library_change(&paths, || err(library::undo(&paths))),
            move |result| {
                match result {
                    Ok(true) => dialog.toast("Последнее изменение отменено"),
                    Ok(false) => dialog.toast("История пуста"),
                    Err(error) => dialog.toast(&error),
                }
                dialog.refresh_main();
                dialog.load();
            },
        );
    }

    fn render_batch(self: &Rc<Self>) {
        clear_box(&self.batch_list);
        self.batch_status
            .set_text(&format!("Выбрано: {}", self.checked.borrow().len()));
        let query = self.batch_search.text().to_string();
        let effect = self.ui.inner.borrow().effect.clone();
        let visible: Vec<GuiApp> = self
            .apps
            .iter()
            .filter(|app| studio::matches_text(&app.name, &app.app_id, &query))
            .cloned()
            .collect();
        if visible.is_empty() {
            self.batch_list.append(&make_label(
                if self.apps.is_empty() {
                    "Нет доступных приложений"
                } else {
                    "Ничего не найдено"
                },
                &["dim-label"],
            ));
            return;
        }
        for app in visible {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.append(&icon_image(&app.display_icon(), 32, effect.as_ref()));
            let check = gtk::CheckButton::with_label(&app.name);
            check.set_hexpand(true);
            check.set_active(self.checked.borrow().contains(&app.app_id));
            row.append(&check);
            row.append(&ellipsized_label(
                &app.app_id,
                &["dim-label", "caption"],
                24,
            ));
            if app.custom.is_some() {
                let badge = make_label("своя", &["custom-badge"]);
                badge.set_valign(gtk::Align::Center);
                row.append(&badge);
            }
            self.batch_list.append(&row);
            let dialog = self.clone();
            let app_id = app.app_id.clone();
            check.connect_toggled(move |button| {
                if button.is_active() {
                    dialog.checked.borrow_mut().insert(app_id.clone());
                } else {
                    dialog.checked.borrow_mut().remove(&app_id);
                }
                dialog
                    .batch_status
                    .set_text(&format!("Выбрано: {}", dialog.checked.borrow().len()));
            });
        }
    }

    fn save_batch_pack(self: &Rc<Self>) {
        let name = self.batch_pack_name.text().trim().to_owned();
        if name.is_empty() {
            self.batch_status.set_text("Введите название набора");
            return;
        }
        let checked = self.checked.borrow().clone();
        let selections: Vec<library::PackSelection> = self
            .apps
            .iter()
            .filter(|app| checked.contains(&app.app_id))
            .map(|app| {
                if self.tray_mode {
                    library::PackSelection::tray(app.app_id.clone())
                } else {
                    library::PackSelection::dock(app.app_id.clone())
                }
            })
            .collect();
        if selections.is_empty() {
            self.batch_status.set_text("Сначала отметьте приложения");
            return;
        }
        let checked_count = selections.len();
        let paths = self.ui.inner.borrow().paths.clone();
        let pack_name = name.clone();
        let dialog = self.clone();
        self.batch_status.set_text("Сохраняю набор…");
        spawn(
            move || err(library::save_pack_selected(&paths, &pack_name, &selections)),
            move |result| match result {
                Ok(saved) => {
                    let message = if saved < checked_count {
                        format!(
                            "Сохранено в набор «{name}»: {saved} из {checked_count}. У остальных нет заменённой иконки."
                        )
                    } else {
                        format!("Сохранено в набор «{name}»: {saved}")
                    };
                    dialog.batch_pack_name.set_text("");
                    dialog.batch_status.set_text(&message);
                    dialog.toast(&message);
                    dialog.load();
                }
                Err(error) => {
                    dialog.batch_status.set_text(&error);
                    dialog.toast(&error);
                }
            },
        );
    }

    fn confirm_batch_reset(self: &Rc<Self>) {
        let count = self.checked.borrow().len();
        if count == 0 {
            self.batch_status.set_text("Сначала отметьте приложения");
            return;
        }
        let dialog = self.clone();
        confirm(
            &self.window.clone(),
            "Сбросить выбранные иконки?",
            &format!("Приложений: {count}"),
            "Сбросить",
            move || dialog.run_batch(true),
        );
    }

    fn run_batch(self: &Rc<Self>, reset: bool) {
        let checked = self.checked.borrow().clone();
        let selected: Vec<GuiApp> = self
            .apps
            .iter()
            .filter(|app| checked.contains(&app.app_id))
            .cloned()
            .collect();
        if selected.is_empty() {
            self.batch_status.set_text("Сначала отметьте приложения");
            return;
        }
        let paths = self.ui.inner.borrow().paths.clone();
        let config = core::load_config(&paths).ok();
        let jobs: Vec<(GuiApp, String, Option<PathBuf>)> = selected
            .into_iter()
            .map(|app| {
                let source = config
                    .as_ref()
                    .and_then(|config| source_value(config, self.tray_mode, &app.app_id))
                    .unwrap_or_else(|| app.icon.clone());
                let theme_path = if !source.contains('/') && !is_url(&source) {
                    theme_file(&source, 256)
                } else {
                    None
                };
                (app, source, theme_path)
            })
            .collect();
        let tray_mode = self.tray_mode;
        let scale = self.batch_scale.value();
        let normalize = self.batch_normalize.is_active();
        self.batch_status.set_text("Выполняю…");
        let dialog = self.clone();
        spawn(
            move || {
                let history_paths = paths.clone();
                with_history(&history_paths, move || {
                    let total = jobs.len();
                    let mut done = 0usize;
                    let mut errors: Vec<String> = Vec::new();
                    for (app, source, theme_path) in jobs {
                        let result = (|| -> Result<(), String> {
                            if reset {
                                if tray_mode {
                                    err(core::reset_tray(&app.app_id, &paths))?;
                                } else {
                                    err(core::reset_override(&app.app_id, &paths))?;
                                }
                                return Ok(());
                            }
                            let value = if normalize {
                                let path = if is_url(&source) {
                                    err(core::download_url(&source, &paths))?
                                } else if source.contains('/') {
                                    PathBuf::from(expand_home(&source))
                                } else {
                                    theme_path.ok_or_else(|| {
                                        format!("Не найдена иконка темы: {source}")
                                    })?
                                };
                                err(studio::normalized_file(&paths.data, &path))?
                                    .to_string_lossy()
                                    .into_owned()
                            } else {
                                source
                            };
                            if tray_mode {
                                let aliases = tray::aliases(&app.app_id, &app.name);
                                err(core::set_tray(&app.app_id, &value, scale, aliases, &paths))?;
                            } else {
                                err(core::set_override(&app.app_id, &value, scale, &paths))?;
                            }
                            Ok(())
                        })();
                        match result {
                            Ok(()) => done += 1,
                            Err(error) => errors.push(format!("{}: {error}", app.name)),
                        }
                    }
                    if tray_mode {
                        if tray::status(&paths).supported {
                            if let Err(error) = err(tray::install(&paths)) {
                                errors.push(format!("трей требует ремонта: {error}"));
                            }
                        }
                    } else if let Err(error) = err(palette::ensure_dock(&paths)) {
                        errors.push(format!("док не обновлён: {error}"));
                    }
                    if errors.is_empty() {
                        Ok(done)
                    } else {
                        Err(format!("Готово: {done} из {total}. {}", errors.join(" · ")))
                    }
                })
            },
            move |result| {
                match result {
                    Ok(count) => {
                        dialog.batch_status.set_text(&format!("Готово: {count}"));
                        dialog.toast(&format!("Массово готово: {count}"));
                    }
                    Err(error) => {
                        dialog.batch_status.set_text(&error);
                        dialog.toast(&error);
                    }
                }
                dialog.refresh_main();
                dialog.load();
            },
        );
    }
}

pub fn run(paths: crate::core::Paths) -> i32 {
    let app = gtk::Application::builder()
        .application_id("io.github.othori.iconize")
        .build();
    let holder: Rc<RefCell<Option<Shared>>> = Rc::new(RefCell::new(None));
    app.connect_activate(move |app| {
        let mut holder = holder.borrow_mut();
        if holder.is_none() {
            *holder = Some(Ui::new(app, paths.clone()));
        }
        if let Some(ui) = holder.as_ref() {
            ui.window.present();
        }
    });
    app.run_with_args::<&str>(&[]).value()
}
