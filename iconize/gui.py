'''GTK4/Adwaita interface for Iconize.'''
from __future__ import annotations

import threading
from pathlib import Path

import gi

gi.require_version('Gtk', '4.0')
gi.require_version('Adw', '1')
from gi.repository import Adw, Gdk, Gio, GLib, GObject, Gtk, Pango

from . import core, palette, providers, tray, library, studio

CSS = '''
/* Native surfaces follow the system light, dark and high-contrast variants. */
.studio { font-family: "Inter", "Adwaita Sans", sans-serif; }
.studio headerbar { background: @window_bg_color; box-shadow: none; }
.studio-header { border-bottom: 1px solid alpha(currentColor, 0.09); }
.brand-mark { margin: 0 2px 0 4px; }
.brand-title { font-size: 1.24em; font-weight: 750; letter-spacing: -0.5px; }
.studio-tabs { padding: 3px; border-radius: 11px; background: alpha(currentColor, 0.065); }
.studio-tabs button { background: transparent; padding: 5px 16px; border-radius: 8px; min-height: 22px; box-shadow: none; }
.studio-tabs button:hover { background: alpha(currentColor, 0.055); }
.studio-tabs button:checked { background: color-mix(in srgb, var(--accent-color) 20%, @window_bg_color); color: var(--accent-color); box-shadow: 0 1px 3px alpha(black, 0.1); }
.sidebar-pane { background: @sidebar_bg_color; color: @sidebar_fg_color; border-right: 1px solid alpha(currentColor, 0.08); }
list.navigation-sidebar { background: transparent; padding: 0 8px; }
list.navigation-sidebar row { border-radius: 10px; margin: 1px 0; padding: 0; transition: background 140ms ease; }
list.navigation-sidebar row:hover { background: alpha(currentColor, 0.05); }
list.navigation-sidebar row:selected { background: color-mix(in srgb, var(--accent-color) 16%, transparent); }
.catalog-count { font-size: 0.88em; font-feature-settings: "tnum"; opacity: 0.75; }
.app-name { font-weight: 600; }
.app-caption { opacity: 0.65; font-size: 0.83em; }
.editor-group {
  background: @card_bg_color;
  color: @card_fg_color;
  border-radius: 14px;
  border: 1px solid alpha(currentColor, 0.09);
  box-shadow: 0 1px 2px alpha(black, 0.04);
}
.canvas { border-radius: 18px; border: 1px solid alpha(currentColor, 0.10); }
.canvas-dark { background: #22232b; color: #f0eff7; }
.canvas-light { background: #f2f2f7; color: #272731; }
.canvas image.art { -gtk-icon-shadow: 0 5px 8px alpha(black, 0.10); }
.canvas .sample-title { font-size: 0.92em; font-weight: 600; }
.canvas .canvas-action { min-height: 22px; min-width: 22px; padding: 4px; color: inherit; }
.canvas .canvas-action:hover { background: alpha(currentColor, 0.10); }
.preview-arrow { opacity: 0.50; }
.scale-value { font-feature-settings: "tnum"; font-weight: 650; color: var(--accent-color); }
.studio-title { font-size: 1.72em; font-weight: 750; letter-spacing: -0.6px; }
.studio-heading { font-size: 1.05em; font-weight: 650; }
.studio-source button { min-height: 26px; }
.studio-source entry { min-height: 36px; }
.dock-preview image { padding: 4px; border: 1px solid transparent; border-radius: 12px; }
.dock-preview image.active-sample { background: alpha(currentColor, 0.09); border-color: alpha(currentColor, 0.24); }
.dock-preview { padding: 6px 9px; border-radius: 18px; box-shadow: 0 3px 12px alpha(black, 0.10); }
.palette-strip { border-radius: 9px; }
.palette-samples { padding: 8px 14px; border-radius: 14px; }
button.icon-card {
  border-radius: 12px; padding: 12px 6px;
  background: alpha(currentColor, 0.035);
  border: 1px solid alpha(currentColor, 0.06);
  transition: background 140ms ease, border-color 140ms ease;
}
button.icon-card:hover { background: color-mix(in srgb, var(--accent-color) 10%, transparent); }
button.icon-card.picked {
  background: color-mix(in srgb, var(--accent-color) 14%, transparent);
  border-color: var(--accent-color);
}
.provider-badge { opacity: 0.7; font-size: 0.85em; background: alpha(currentColor, 0.05); border-radius: 5px; padding: 1px 6px; }

.library-nav button { padding: 8px 2px; border-radius: 8px; }
.library-nav button:hover { background: alpha(currentColor, 0.06); }
.library-card { padding: 14px; }
.library-card .pack-art { padding: 6px 0; }
.preview-panel { padding: 14px; }
.section-title { font-weight: 700; letter-spacing: 0; }
button.pill { padding: 8px 18px; border-radius: 8px; font-weight: 600; }
.action-bar { background: @window_bg_color; }
statuspage.compact > scrolledwindow > viewport > clamp > box > .icon { -gtk-icon-size: 64px; }
statuspage.compact { padding: 12px; }
button.chip { border-radius: 8px; padding: 4px 12px; min-height: 0; }
button.chip:checked { background: var(--accent-bg-color); color: var(--accent-fg-color); }

.dock-dark { background: #353640; color: #ffffff; }
.dock-light { background: white; color: #141418; }
button, entry { border-radius: 8px; }
.status-pill { padding: 4px 8px; }
.status-pill button { padding: 2px; min-height: 0; }
.status-pill image.success { color: var(--success-color); }
.status-pill image.warning { color: var(--warning-color); }
.mono { font-family: monospace; }
.custom-badge { color: var(--accent-color); background: color-mix(in srgb, var(--accent-color) 13%, transparent); border-radius: 5px; padding: 2px 7px; font-size: 0.8em; font-weight: 600; }
.warn-badge { opacity: 0.75; background: alpha(currentColor, 0.07); border-radius: 5px; padding: 2px 7px; font-size: 0.8em; }
'''


def _load_css():
    display = Gdk.Display.get_default()
    if display is None:
        return
    provider = Gtk.CssProvider()
    try:
        provider.load_from_string(CSS)
    except AttributeError:
        provider.load_from_data(CSS.encode('utf-8'))
    Gtk.StyleContext.add_provider_for_display(
        display, provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)


def _label(text='', css=(), xalign=0.0, ellipsize=False, max_chars=None):
    label = Gtk.Label(label=text, xalign=xalign)
    for name in css:
        label.add_css_class(name)
    if ellipsize:
        label.set_ellipsize(Pango.EllipsizeMode.END)
    if max_chars:
        label.set_max_width_chars(max_chars)
    return label


def _show_frame(image, frame, effect=None):
    if effect:
        side = image.get_pixel_size() * image.get_scale_factor()
        frame = palette.preview(frame, effect['colors'], effect['discrete'], side)
    texture = Gdk.MemoryTexture.new(frame.width, frame.height, Gdk.MemoryFormat.R8G8B8A8,
                                    GLib.Bytes.new(frame.tobytes()), frame.width * 4)
    image.set_from_paintable(texture)


def _show_icon(image, value, effect=None):
    if effect and value:
        try:
            frame = _sample_frame(value, image.get_pixel_size())
        except (OSError, ValueError, ImportError):
            pass
        else:
            _show_frame(image, frame, effect)
            return
    if value and '/' in value and Path(value).is_file():
        image.set_from_file(value)
    else:
        image.set_from_icon_name(value if value and '/' not in value else 'image-missing-symbolic')


def _sample_frame(value, size):
    if '/' not in value:
        theme = Gtk.IconTheme.get_for_display(Gdk.Display.get_default())
        if not theme.has_icon(value):
            raise ValueError('Нет такой иконки в теме')
        icon = theme.lookup_icon(value, None, size, 1, Gtk.TextDirection.LTR, Gtk.IconLookupFlags(0))
        file = icon.get_file()
        if not file or not file.get_path():
            raise ValueError('Нет файла иконки')
        value = file.get_path()
    frame = core.icon_frame(value, crop_render=False)
    frame.thumbnail((size * 4, size * 4))
    return frame


def icon_widget(value, size=48, effect=None):
    image = Gtk.Image(pixel_size=size)
    _show_icon(image, value, effect)
    return image


def _column(spacing=12, margin=0):
    return Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=spacing,
                   margin_start=margin, margin_end=margin, margin_top=margin, margin_bottom=margin)


PREVIEW_SIZE = 160


class MainWindow(Adw.ApplicationWindow):
    def __init__(self, app):
        super().__init__(application=app)
        _load_css()
        self.set_title('Iconize')
        self.add_css_class('studio')
        self.set_default_size(1120, 820)
        self.set_size_request(520, 460)
        self._pins = studio.pins()
        self._neighbours = {}
        self._dock_cache = {}
        self._source_frame = None
        self._desktops = {}
        self.selected = None
        self.query = ''
        self._tray_stop = None
        self._pending_tray = None
        self._tray_apps = []
        self._tray_status = ''
        self._tray_backend = tray.backend()
        self.connect('close-request', self._stop_tray)
        self._refreshing = False
        self._preview_timer = None
        self._applying = False
        self._valid = self._downloading = False
        self._preview_frame = None
        self._loading = False
        self._search_source = None
        self._online_generation = 0
        self._hits = []
        self._previews = []
        self._filter = ''
        self._picked_url = ''
        self._card_buttons = []
        self._picked_path = ''

        self.toast_overlay = Adw.ToastOverlay()
        self.set_content(self.toast_overlay)
        toolbar = Adw.ToolbarView()
        self.toast_overlay.set_child(toolbar)

        header = Adw.HeaderBar()
        header.add_css_class('studio-header')
        self.sidebar_toggle = Gtk.ToggleButton(icon_name='sidebar-show-symbolic',
                                               tooltip_text='Список приложений', active=True)
        self.sidebar_toggle.add_css_class('flat')
        header.pack_start(self.sidebar_toggle)
        brand = Gtk.Box(spacing=7)
        logo = Path(__file__).resolve().parents[1] / 'data/iconize.png'
        mark = icon_widget(str(logo) if logo.is_file() else 'iconize', 30)
        mark.add_css_class('brand-mark')
        brand.append(mark)
        brand.append(_label('Iconize', ('brand-title',)))
        header.pack_start(brand)
        self.tabs = Gtk.Box(homogeneous=True, valign=Gtk.Align.CENTER)
        self.tabs.add_css_class('studio-tabs')
        self.dock_tab = Gtk.ToggleButton(active=True)
        self.use_tray = Gtk.ToggleButton()
        self.use_tray.set_group(self.dock_tab)
        for tab, label, icon, shortcut in [
                (self.dock_tab, 'Док', 'view-grid-symbolic', 'Ctrl+1'),
                (self.use_tray, 'Трей', 'view-more-horizontal-symbolic', 'Ctrl+2')]:
            tab.set_child(Adw.ButtonContent(label=label, icon_name=icon))
            tab.set_tooltip_text(label + ' · ' + shortcut)
            self.tabs.append(tab)
        self.use_tray.set_sensitive(tray.supported())
        self.use_tray.connect('toggled', self._switch_target)
        header.set_title_widget(self.tabs)
        self.menu = Gtk.MenuButton(icon_name='open-menu-symbolic', tooltip_text='Действия')
        popover = Gtk.Popover()
        actions = _column(4)
        for label, callback in [('Импорт из Shima', self.on_import), ('Сбросить все иконки…', self.on_reset_all)]:
            button = Gtk.Button(label=label)
            button.add_css_class('flat')
            button.connect('clicked', lambda b, fn=callback: (popover.popdown(), fn(b)))
            actions.append(button)
        popover.set_child(actions)
        self.menu.set_popover(popover)
        header.pack_end(self.menu)
        self.palette_btn = Gtk.Button()
        self.palette_btn.add_css_class('flat')
        palette_title = Gtk.Box(spacing=7)
        self.palette_mark = Gtk.DrawingArea(content_width=36, content_height=16, valign=Gtk.Align.CENTER)
        self.palette_mark.set_draw_func(self._draw_palette)
        palette_title.append(self.palette_mark)
        self.palette_text = _label('Палитра', ('heading',))
        palette_title.append(self.palette_text)
        self.palette_btn.set_child(palette_title)
        self.palette_btn.set_tooltip_text('Цвета дока, трея и панели')
        self.palette_btn.connect('clicked', self.on_palette)
        header.pack_end(self.palette_btn)
        toolbar.add_top_bar(header)

        self.split = Adw.OverlaySplitView(min_sidebar_width=264, max_sidebar_width=286,
                                          sidebar_width_fraction=0.265)
        self.split.set_sidebar(self._build_sidebar())
        self.split.set_content(self._build_content())
        self.split.bind_property('show-sidebar', self.sidebar_toggle, 'active',
                                 GObject.BindingFlags.BIDIRECTIONAL | GObject.BindingFlags.SYNC_CREATE)
        toolbar.set_content(self.split)
        compact = Adw.Breakpoint.new(Adw.BreakpointCondition.parse('max-width: 845px'))
        compact.add_setter(self.split, 'collapsed', True)
        compact.add_setter(brand, 'visible', False)
        compact.add_setter(self.palette_text, 'visible', False)
        self.add_breakpoint(compact)
        self.split.connect('notify::collapsed', lambda view, _: view.set_show_sidebar(not view.get_collapsed()))
        try:
            self._pin_monitor = Gio.File.new_for_path(str(studio.pin_path())).monitor_file(
                Gio.FileMonitorFlags.NONE, None)
        except GLib.Error:
            self._pin_monitor = None
        else:
            self._pin_monitor.connect('changed', self._pins_changed)
            self.connect('close-request', lambda *_: (self._pin_monitor.cancel(), False)[1])
        try:
            file = Gio.File.new_for_path(str(palette.wallpaper_path()))
            self._accent_monitor = file.monitor_file(Gio.FileMonitorFlags.NONE, None)
        except GLib.Error:
            self._accent_monitor = None
        else:
            self._accent_monitor.connect('changed', self._accent_changed)
            self.connect('close-request', self._stop_monitor)
        self.wallpaper_accent = palette.wallpaper_accent()
        keys = Gtk.EventControllerKey()
        keys.connect('key-pressed', self._on_key_pressed)
        self.add_controller(keys)
        self.refresh()
        self._update_tray_status()

    # -- layout -------------------------------------------------------------

    def _build_sidebar(self):
        sidebar = _column(6)
        sidebar.add_css_class('sidebar-pane')
        self.search = Gtk.SearchEntry(placeholder_text='Найти приложение',
                                      margin_start=14, margin_end=14, margin_top=16)
        self.search.connect('search-changed', self.on_search)
        sidebar.append(self.search)
        heading = Gtk.Box(spacing=7, margin_start=18, margin_end=12, margin_top=4)
        self.app_heading = _label('Приложения', ('heading',))
        heading.append(self.app_heading)
        self.count_label = _label('', ('catalog-count',))
        self.count_label.set_hexpand(True)
        heading.append(self.count_label)
        self.custom_only = Gtk.ToggleButton(icon_name='view-filter-symbolic', tooltip_text='Только свои')
        self.custom_only.connect('toggled', lambda *_: self.refresh())
        self.custom_only.add_css_class('flat')
        heading.append(self.custom_only)
        sidebar.append(heading)
        status_box = Gtk.Box(spacing=6, margin_start=14, margin_end=14, margin_top=8)
        status_box.add_css_class('status-pill')
        self.status_icon = Gtk.Image(pixel_size=14)
        status_box.append(self.status_icon)
        self.tray_status_label = _label('Трей…', ('caption',), ellipsize=True, max_chars=30)
        self.tray_status_label.set_hexpand(True)
        self.tray_status_label.set_valign(Gtk.Align.CENTER)
        status_box.append(self.tray_status_label)
        self.repair_btn = Gtk.Button(icon_name='view-refresh-symbolic', tooltip_text='Починить интеграцию трея')
        self.repair_btn.add_css_class('flat')
        self.repair_btn.connect('clicked', self.on_repair_tray)
        status_box.append(self.repair_btn)
        scrolled = Gtk.ScrolledWindow(vexpand=True)
        scrolled.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
        self.listbox = Gtk.ListBox(selection_mode=Gtk.SelectionMode.SINGLE)
        self.listbox.add_css_class('navigation-sidebar')
        self.listbox.set_placeholder(_label('Ничего не найдено', ('dim-label',), xalign=0.5))
        self.listbox.connect('row-selected', self.on_row_selected)
        scrolled.set_child(self.listbox)
        sidebar.append(scrolled)
        sidebar.append(Gtk.Separator())
        sidebar.append(status_box)
        navigation = Gtk.Box(homogeneous=True, spacing=4, margin_start=8, margin_end=8, margin_top=6, margin_bottom=8)
        navigation.add_css_class('library-nav')
        for title, icon, page in [('Наборы', 'folder-pictures-symbolic', 'packs'),
                                  ('Избранное', 'starred-symbolic', 'favorites'),
                                  ('История', 'document-open-recent-symbolic', 'history'),
                                  ('Массово', 'edit-select-all-symbolic', 'batch')]:
            button = Gtk.Button(tooltip_text={'batch': 'Массовое изменение'}.get(page, title))
            button.add_css_class('flat')
            tab = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=3, halign=Gtk.Align.CENTER)
            tab.append(Gtk.Image(icon_name=icon, pixel_size=18))
            tab.append(_label(title, ('caption',), xalign=0.5))
            button.set_child(tab)
            button.connect('clicked', lambda _, p=page: self.open_library(p))
            navigation.append(button)
        sidebar.append(navigation)
        return sidebar

    def _build_content(self):
        self.scrolled = Gtk.ScrolledWindow(hexpand=True, vexpand=True)
        self.scrolled.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
        clamp = Adw.Clamp(maximum_size=880, tightening_threshold=660)
        self.stack = Gtk.Stack(vhomogeneous=False, hhomogeneous=False)
        placeholder = Adw.StatusPage(icon_name='image-x-generic-symbolic', title='Приложения',
                                     description='Нет выбранного приложения')
        self.placeholder = placeholder
        self.stack.add_named(placeholder, 'placeholder')
        self.stack.add_named(self._build_editor(), 'editor')
        clamp.set_child(self.stack)
        self.scrolled.set_child(clamp)
        # Apply stays visible however small the window is.
        bar_clamp = Adw.Clamp(maximum_size=880, tightening_threshold=660)
        bar_clamp.set_child(self.action_bar)
        self.action_wrap = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        self.action_wrap.add_css_class('action-bar')
        self.action_wrap.append(bar_clamp)
        self.action_wrap.set_visible(False)
        self.stack.connect('notify::visible-child-name',
                           lambda s, _p: self.action_wrap.set_visible(s.get_visible_child_name() == 'editor'))
        content = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, hexpand=True)
        content.append(self.scrolled)
        content.append(Gtk.Separator())
        content.append(self.action_wrap)
        return content

    def _build_editor(self):
        editor = _column(16, 24)
        heading = Gtk.Box(spacing=8)
        title = _column(2)
        title.set_hexpand(True)
        self.name_label = _label('', ('studio-title',), ellipsize=True)
        self.id_label = _label('', ('dim-label', 'caption', 'mono'), ellipsize=True)
        title.append(self.name_label)
        title.append(self.id_label)
        heading.append(title)
        self.export_btn = Gtk.Button(icon_name='document-save-as-symbolic', valign=Gtk.Align.CENTER,
                                     tooltip_text='Экспортировать результат в PNG · Ctrl+S')
        self.export_btn.connect('clicked', self.on_export)
        heading.append(self.export_btn)
        self.reset_btn = Gtk.Button(valign=Gtk.Align.CENTER)
        self.reset_btn.set_icon_name('edit-undo-symbolic')
        self.reset_btn.set_tooltip_text('Вернуть исходную иконку')
        self.reset_btn.connect('clicked', self.on_reset)
        heading.append(self.reset_btn)
        editor.append(heading)
        self.canvas = group = Gtk.Overlay()
        group.add_css_class('canvas')
        self.dots = Gtk.DrawingArea()
        self.dots.set_draw_func(self._draw_dots)
        group.set_child(self.dots)
        surface = _column(14)
        group.add_overlay(surface)
        group.set_measure_overlay(surface, True)
        group.set_overflow(Gtk.Overflow.HIDDEN)
        preview = Gtk.Box(margin_top=16, margin_start=20, margin_end=20)
        self.current_image = Gtk.Image(pixel_size=PREVIEW_SIZE)
        self.hero_image = Gtk.Image(pixel_size=PREVIEW_SIZE)
        for image, label in [(self.current_image, 'Сейчас'), (self.hero_image, 'Результат')]:
            column = _column(6)
            column.set_hexpand(True)
            image.add_css_class('art')
            column.append(image)
            column.append(_label(label, ('sample-title',), xalign=0.5))
            preview.append(column)
            if image is self.current_image:
                arrow = Gtk.Image(icon_name='go-next-symbolic', pixel_size=24, margin_bottom=24)
                arrow.add_css_class('preview-arrow')
                preview.append(arrow)
        surface.append(preview)
        drop = Gtk.DropTarget.new(Gdk.FileList, Gdk.DragAction.COPY)
        drop.connect('drop', self._on_icon_drop)
        group.add_controller(drop)

        editor.append(group)
        controls = _column(12)
        scale_row = Gtk.Box(spacing=10)
        scale_row.append(_label('Масштаб', ('heading',)))
        self.scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, core.MIN_SCALE, core.MAX_SCALE, 0.05)
        self.scale.set_digits(2)
        self.scale.set_round_digits(2)
        self.scale.set_value(1.0)
        self.scale.set_hexpand(True)
        self.scale.set_tooltip_text('Размер иконки от 50 до 300 %. Выше 200 % края могут обрезаться.')
        self.scale.connect('value-changed', self.on_scale_changed)
        scale_row.append(self.scale)
        self.scale_label = _label('100 %', ('scale-value',), xalign=1)
        self.scale_label.set_width_chars(6)
        scale_row.append(self.scale_label)
        self.default_size = Gtk.Button(icon_name='edit-undo-symbolic', tooltip_text='Вернуть размер 100 %')
        self.default_size.add_css_class('flat')
        self.default_size.connect('clicked', lambda *_: self.scale.set_value(1.0))
        scale_row.append(self.default_size)
        controls.append(scale_row)
        normalize = Gtk.Button(icon_name='zoom-fit-best-symbolic', tooltip_text='Убрать прозрачные поля')
        normalize.connect('clicked', self.on_normalize)
        scale_row.append(normalize)
        editor.append(controls)

        sources = Gtk.Box(spacing=4)
        modes = Gtk.Box(valign=Gtk.Align.CENTER)
        modes.add_css_class('studio-tabs')
        self.file_tab = Gtk.ToggleButton(label='Источник', active=True)
        self.catalog_tab = Gtk.ToggleButton(label='Каталог')
        self.catalog_tab.set_group(self.file_tab)
        self.variants_tab = Gtk.ToggleButton(label='Из наборов')
        self.variants_tab.set_group(self.file_tab)
        self._variants_generation = 0
        modes.append(self.file_tab)
        modes.append(self.catalog_tab)
        modes.append(self.variants_tab)
        sources.append(modes)
        sources.append(Gtk.Box(hexpand=True))
        self.borrow_btn = Gtk.Button(label='Из дока', tooltip_text='Взять иконку этого приложения из дока')
        self.borrow_btn.connect('clicked', self._borrow_dock)
        sources.append(self.borrow_btn)
        favorite = Gtk.Button(icon_name='non-starred-symbolic', tooltip_text='Добавить в избранное')
        favorite.add_css_class('flat')
        favorite.connect('clicked', self.on_favorite)
        sources.append(favorite)
        editor.append(sources)
        self.inputs = Gtk.Stack(vhomogeneous=False, hhomogeneous=False)
        self.inputs.set_transition_type(Gtk.StackTransitionType.CROSSFADE)
        self.inputs.set_transition_duration(120)
        for button in (self.file_tab, self.catalog_tab, self.variants_tab):
            button.connect('toggled', self._change_source)
        choices = _column(6)
        self.variants_message = _label('', ('dim-label', 'caption'))
        choices.append(self.variants_message)
        self.variants_row = Gtk.Box(spacing=8)
        row_scroll = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.AUTOMATIC,
                                        vscrollbar_policy=Gtk.PolicyType.NEVER)
        row_scroll.set_child(self.variants_row)
        choices.append(row_scroll)
        self.inputs.add_named(choices, 'variants')
        editor.append(self.inputs)
        local = _column(8)
        local.add_css_class('studio-source')
        file_row = Gtk.Box(spacing=8)
        self.icon_entry = Gtk.Entry(placeholder_text='Путь, ссылка или имя из темы', hexpand=True,
                                    primary_icon_name='image-x-generic-symbolic')
        self.icon_entry.connect('changed', self.on_icon_entry_changed)
        file_row.append(self.icon_entry)
        choose_btn = Gtk.Button()
        choose_btn.set_child(Adw.ButtonContent(icon_name='document-open-symbolic', label='Открыть'))
        choose_btn.connect('clicked', self.on_choose)
        file_row.append(choose_btn)
        local.append(file_row)
        local.append(_label('Можно перетащить файл прямо на холст', ('dim-label', 'caption')))
        self.inputs.add_named(local, 'local')
        self.inputs.set_visible_child_name('local')
        btn_row = Gtk.Box(spacing=12, margin_start=20, margin_end=20, margin_top=10, margin_bottom=10)
        self.action_bar = btn_row
        self.status_label = _label('', ('dim-label',))
        self.status_label.set_hexpand(True)
        self.status_label.set_ellipsize(Pango.EllipsizeMode.END)
        self.status_label.set_max_width_chars(36)
        btn_row.append(self.status_label)
        self.apply_btn = Gtk.Button(label='Применить', valign=Gtk.Align.CENTER, width_request=180)
        self.apply_btn.add_css_class('suggested-action')
        self.apply_btn.add_css_class('pill')
        self.apply_btn.connect('clicked', self.on_apply)
        btn_row.append(self.apply_btn)
        self.dock_dark = Gtk.ToggleButton(active=Adw.StyleManager.get_default().get_dark(),
                                          tooltip_text='Переключить фон предпросмотра')
        self.dock_dark.connect('toggled', lambda *_: self._dock_preview())
        options = Gtk.MenuButton(icon_name='sliders-horizontal-symbolic',
                                 tooltip_text='Размер и состав предпросмотра')
        if not Gtk.IconTheme.get_for_display(self.get_display()).has_icon(options.get_icon_name()):
            options.set_icon_name('emblem-system-symbolic')
        for action, edge in [(self.dock_dark, Gtk.Align.END), (options, Gtk.Align.START)]:
            action.add_css_class('flat')
            action.add_css_class('canvas-action')
            action.set_halign(edge)
            action.set_valign(Gtk.Align.START)
            action.set_margin_top(10)
            action.set_margin_start(10)
            action.set_margin_end(10)
            group.add_overlay(action)
        popover = Gtk.Popover()
        settings = _column(12, 8)
        settings.append(_label('Размер предпросмотра', ('dim-label',)))
        self.dock_size = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, 24, 72, 4)
        self.dock_size.set_value(48)
        self.dock_size.set_size_request(200, -1)
        self.dock_size.connect('value-changed', lambda *_: self._dock_preview())
        settings.append(self.dock_size)
        choose_dock = Gtk.Button(label='Выбрать соседние иконки…')
        choose_dock.add_css_class('flat')
        choose_dock.connect('clicked', lambda *_, p=popover: (p.popdown(), self.open_library('preview')))
        settings.append(choose_dock)
        popover.set_child(settings)
        options.set_popover(popover)
        self.dock_preview = Gtk.Box(spacing=4, halign=Gtk.Align.CENTER)
        self.dock_preview.add_css_class('dock-preview')
        dock_scroll = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.AUTOMATIC,
                                        vscrollbar_policy=Gtk.PolicyType.NEVER, margin_bottom=16,
                                        margin_start=10, margin_end=10)
        dock_scroll.set_child(self.dock_preview)
        surface.append(dock_scroll)

        online = _column(10)
        online_row = Gtk.Box(spacing=8)
        self.online_entry = Gtk.Entry(placeholder_text='Название приложения, например Telegram',
                                      primary_icon_name='system-search-symbolic')
        self.online_entry.set_hexpand(True)
        self.online_entry.connect('activate', self.on_online_search)
        online_row.append(self.online_entry)
        self.online_btn = Gtk.Button(label='Найти')
        self.online_btn.add_css_class('pill')
        self.online_btn.connect('clicked', self.on_online_search)
        online_row.append(self.online_btn)
        self.author_menu = Gtk.MenuButton(label='Авторы')
        self.author_menu.set_child(Adw.ButtonContent(label='Авторы', icon_name='avatar-default-symbolic'))
        popover = Gtk.Popover()
        scroll = Gtk.ScrolledWindow(width_request=265, height_request=320)
        scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
        authors = _column(2)
        for name, count in providers.authors().items():
            button = Gtk.Button(tooltip_text=f'https://macosicons.com/u/{name}')
            button.add_css_class('flat')
            row = Gtk.Box(spacing=10)
            label = _label('@' + name, ellipsize=True)
            label.set_hexpand(True)
            row.append(label)
            row.append(_label(str(count), ('dim-label',)))
            button.set_child(row)
            button.connect('clicked', self.on_pack, name)
            authors.append(button)
            if name == 'wintence':
                authors.append(Gtk.Separator())
        scroll.set_child(authors)
        popover.set_child(scroll)
        self.author_menu.set_popover(popover)
        online_row.append(self.author_menu)
        online.append(online_row)
        status_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        self.spinner = Gtk.Spinner()
        self.spinner.set_visible(False)
        status_row.append(self.spinner)
        self.online_status = _label('Название, @автор или ссылка на macOSicons', ('dim-label',))
        self.online_status.set_wrap(True)
        self.online_status.set_max_width_chars(60)
        status_row.append(self.online_status)
        online.append(status_row)
        chips_scrolled = Gtk.ScrolledWindow()
        chips_scrolled.set_policy(Gtk.PolicyType.AUTOMATIC, Gtk.PolicyType.NEVER)
        self.chips_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        chips_scrolled.set_child(self.chips_box)
        online.append(chips_scrolled)
        self.online_flow = Gtk.FlowBox(
            selection_mode=Gtk.SelectionMode.NONE, homogeneous=True,
            max_children_per_line=5, min_children_per_line=2,
            column_spacing=10, row_spacing=10)
        online.append(self.online_flow)
        self.inputs.add_named(online, 'catalog')
        return editor

    # -- helpers ------------------------------------------------------------

    @property
    def _dock_chosen(self):
        return self._neighbours.get(self.use_tray.get_active())

    @_dock_chosen.setter
    def _dock_chosen(self, value):
        self._neighbours[self.use_tray.get_active()] = value

    def _pins_changed(self, *_):
        pins = studio.pins()
        if pins != self._pins:
            self._pins = pins
            self._dock_preview()

    def _borrow_dock(self, *_):
        self.show_source()
        value, scale = self._dock_source
        self.icon_entry.set_text(value)
        self.scale.set_value(scale)

    def _change_source(self, button):
        if not button.get_active():
            return
        self._variants_generation += 1
        if button is self.variants_tab and self.selected:
            self.inputs.set_visible_child_name('variants')
            while child := self.variants_row.get_first_child():
                self.variants_row.remove(child)
            self.variants_message.set_text('Ищу варианты в сохранённых наборах…')
            threading.Thread(target=self._variants_worker, daemon=True,
                             args=(self._variants_generation, self.selected.app_id)).start()
        elif button is self.catalog_tab:
            self.inputs.set_visible_child_name('catalog')
            self.online_entry.grab_focus()
            self.online_entry.select_region(0, -1)
        else:
            self.inputs.set_visible_child_name('local')

    def _variants_worker(self, generation, app_id):
        # A collection can contain hundreds of megabytes of embedded artwork.
        try:
            choices = studio.variants(app_id)
            message = 'Примерить иконку' if choices else 'В наборах пока нет иконок этого приложения'
        except (OSError, ValueError, KeyError, TypeError) as exc:
            choices, message = [], 'Не удалось прочитать наборы · ' + str(exc)
        GLib.idle_add(self._variants_ready, generation, choices, message)

    def _variants_ready(self, generation, choices, message):
        if generation != self._variants_generation or not self.selected:
            return False
        self.variants_message.set_text(message)
        for title, path, scale in choices:
            item = Gtk.Button(tooltip_text=title)
            item.add_css_class('icon-card')
            item.set_child(icon_widget(path, 54))
            item.connect('clicked', self._pick_variant, path, scale)
            self.variants_row.append(item)
        return False

    def _pick_variant(self, item, path, scale):
        for other in self.variants_row:
            other.remove_css_class('picked')
        item.add_css_class('picked')
        self.variants_message.set_text(item.get_tooltip_text())
        self.icon_entry.set_text(path)
        self.scale.set_value(scale)
        self.scrolled.get_vadjustment().set_value(0)

    def show_source(self):
        self.file_tab.set_active(True)
        self.scrolled.get_vadjustment().set_value(0)

    def _draw_palette(self, _area, cr, width, height):
        colors = getattr(self, '_colors', [])
        for i, value in enumerate(colors):
            color = Gdk.RGBA()
            color.parse(value)
            x = height / 2 + i * (width - height) / max(1, len(colors) - 1)
            cr.arc(x, height / 2, height / 2 - 1, 0, 6.284)
            cr.set_source_rgb(color.red, color.green, color.blue)
            cr.fill_preserve()
            cr.set_source_rgba(0.35, 0.35, 0.4, 0.35)
            cr.set_line_width(1)
            cr.stroke()

    def _draw_dots(self, _area, cr, width, height):
        if self.dock_dark.get_active():
            cr.set_source_rgba(1, 1, 1, 0.105)
        else:
            cr.set_source_rgba(0.11, 0.11, 0.23, 0.12)
        for x in range(width // 2 % 18, width, 18):
            for y in range(height // 2 % 18, height, 18):
                cr.arc(x, y, 0.92, 0, 6.284)
                cr.fill()

    def on_export(self, *_):
        if self._source_frame is None or not self.selected:
            return
        try:
            content = studio.render_png(self._source_frame, self.scale.get_value(), self.effect)
        except (ValueError, OSError) as exc:
            self.toast(str(exc))
            return
        def save(dialog, result):
            try:
                file = dialog.save_finish(result)
                file.replace_contents(content, None, False, Gio.FileCreateFlags.NONE, None)
            except GLib.Error as exc:
                if not exc.matches(Gtk.dialog_error_quark(), Gtk.DialogError.DISMISSED):
                    self.toast('Не удалось сохранить PNG · ' + exc.message)
            else:
                self.toast('PNG сохранён')
        chooser = Gtk.FileDialog(title='Экспортировать иконку',
                                 initial_name=core._sanitize(self.selected.app_id) + '.png')
        chooser.save(self, None, save)

    def toast(self, message):
        self.toast_overlay.add_toast(Adw.Toast.new(message))

    def _preview(self):
        if self._preview_timer:
            GLib.source_remove(self._preview_timer)
            self._preview_timer = None
        value = self.icon_entry.get_text().strip()
        self._input = value
        self._valid = False
        self._preview_frame = None
        self._source_frame = None
        self.icon_entry.set_tooltip_text(value)
        if value.startswith(('https://', 'http://')):
            cached = core.download_path(value)
            if cached.is_file():
                value = str(cached)
        if not value or value.startswith(('https://', 'http://')):
            _show_icon(self.hero_image, self._current, self.effect)
            self._valid = bool(value)
            status = 'Ссылка загрузится при применении' if value else 'Файл не выбран'
        elif '/' not in value and not Path(value).is_file():
            # Use the same theme variant for preview and export, at every scale.
            theme = Gtk.IconTheme.get_for_display(self.get_display())
            icon = theme.lookup_icon(value, None, PREVIEW_SIZE, 1, self.get_direction(), Gtk.IconLookupFlags(0))
            file = icon.get_file()
            self._valid = theme.has_icon(value)
            if self._valid and file and file.get_path():
                self._input = value = file.get_path()
            self.hero_image.set_from_paintable(icon)
            status = 'Иконка из темы' if self._valid else 'Нет такой иконки в теме'
        if value and not value.startswith(('https://', 'http://')) and ('/' in value or Path(value).is_file()):
            try:
                frame = core.icon_frame(value)
                kind = Path(value).suffix[1:].upper() or 'Изображение'
                status = f'{kind}  ·  {frame.width} × {frame.height} пикс.'
                self._source_frame = frame
                if max(frame.size) > PREVIEW_SIZE * 6:
                    frame = frame.copy()
                    frame.thumbnail((PREVIEW_SIZE * 6, PREVIEW_SIZE * 6))
                self._preview_frame = frame
                self._valid = True
            except (OSError, ValueError, ImportError) as exc:
                self.hero_image.set_from_icon_name('image-missing-symbolic')
                status = 'Не удалось открыть файл'
                self.icon_entry.set_tooltip_text(str(exc))
        self.status_label.set_text(status)
        self.on_scale_changed(self.scale)
        self._update_apply()
        return False

    def _update_apply(self):
        allowed = self._valid and not self._applying and not self._downloading
        unsupported = (self.use_tray.get_active() and self._tray_backend == 'sni'
                       and getattr(self.selected, 'capability', '') not in ('', 'theme'))
        self.apply_btn.set_sensitive(allowed and not unsupported)
        self.apply_btn.set_tooltip_text('Этот трей поддерживает только превью' if unsupported else 'Ctrl+Enter')
        self.export_btn.set_sensitive(allowed and self._source_frame is not None)

    def _set_busy(self, busy, status=None):
        self.spinner.set_visible(busy)
        if busy:
            self.spinner.start()
        else:
            self.spinner.stop()
        self.online_btn.set_sensitive(not busy)
        self.author_menu.set_sensitive(not self._downloading)
        if status is not None:
            self.online_status.set_text(status)

    # -- app list -----------------------------------------------------------

    def _stop_monitor(self, *_):
        self._accent_monitor.cancel()
        return False

    def _accent_changed(self, *_):
        accent = palette.wallpaper_accent()
        if accent == self.wallpaper_accent:
            return
        self.wallpaper_accent = accent
        dialog = self.get_visible_dialog()
        if hasattr(dialog, 'update_accent'):
            dialog.update_accent()
        if self.effect and self.effect['wallpaper'] and not self._applying:
            self.refresh_palette()

    def refresh_palette(self):
        # Keep a pending file choice, the online results and the zoom level.
        self.refresh()
        if self.selected:
            _show_icon(self.current_image, self._current, self.effect)
            self._preview()

    def _stop_tray(self, *_):
        self._variants_generation += 1
        if self._tray_stop:
            self._tray_stop.set()
            self._tray_stop = None
        return False

    def _update_tray_status(self):
        if not hasattr(self, 'tray_status_label'):
            return
        status = {}
        try:
            status = tray.status()
        except Exception as exc:
            text = 'Трей: ' + str(exc)
            healthy = False
            conflict = False
        else:
            backend = status.get('backend')
            self._tray_backend = backend
            conflict = bool(status.get('conflict'))
            if conflict:
                text = 'Трей: конфликт overlay'
            elif backend == 'ryoku' and (status.get('stale') or not status.get('overlay_installed')):
                text = 'Ryoku-трей требует ремонта'
            elif status.get('supported'):
                text = 'Трей подключён' if status.get('connected') else 'Нет связи с треем'
            else:
                text = 'Трей недоступен'
            healthy = bool(status.get('supported') and status.get('connected')
                           and not status.get('stale') and not conflict)
        self.status_icon.set_from_icon_name('emblem-ok-symbolic' if healthy else 'dialog-warning-symbolic')
        self.status_icon.remove_css_class('warning' if healthy else 'success')
        self.status_icon.add_css_class('success' if healthy else 'warning')
        self.tray_status_label.set_text(text)
        self.tray_status_label.set_tooltip_text(status.get('error') or text)
        self.repair_btn.set_visible(bool(status.get('supported')))
        self.repair_btn.set_sensitive(not conflict)
        if hasattr(self, 'use_tray') and (status.get('supported') or not self.use_tray.get_active()):
            self.use_tray.set_sensitive(bool(status.get('supported')))

    def on_repair_tray(self, *_):
        self.repair_btn.set_sensitive(False)
        self.tray_status_label.set_text('Чиню трей…')
        threading.Thread(target=self._repair_worker, daemon=True).start()

    def _repair_worker(self):
        try:
            changed = tray.heal()
            error = ''
        except Exception as exc:
            changed = False
            error = str(exc)
        GLib.idle_add(self._repair_done, changed, error)

    def _repair_done(self, changed, error):
        self._update_tray_status()
        self.refresh()
        if error:
            self.toast('Не удалось починить трей: ' + error)
        else:
            self.toast('Трей починен' if changed else 'Трей уже в порядке')
        return False

    def _on_key_pressed(self, _controller, keyval, _keycode, state):
        if self._applying or self.get_visible_dialog():
            return False
        if not (state & Gdk.ModifierType.CONTROL_MASK):
            return False
        if keyval in (Gdk.KEY_f, Gdk.KEY_F):
            self.split.set_show_sidebar(True)
            self.search.grab_focus()
            self.search.select_region(0, -1)
            return True
        if keyval in (Gdk.KEY_Return, Gdk.KEY_KP_Enter):
            self.on_apply(None)
            return True
        if keyval in (Gdk.KEY_s, Gdk.KEY_S) and self.selected and self.export_btn.get_sensitive():
            self.on_export()
            return True
        if keyval == Gdk.KEY_1:
            self.dock_tab.set_active(True)
            return True
        if keyval == Gdk.KEY_2 and self.use_tray.get_sensitive():
            self.use_tray.set_active(True)
            return True
        return False

    def _on_icon_drop(self, _target, value, _x, _y):
        files = value.get_files() if hasattr(value, 'get_files') else []
        for file in files:
            path = file.get_path()
            if path:
                self.show_source()
                self.icon_entry.set_text(path)
                self.toast('Иконка подхвачена: ' + Path(path).name)
                return True
        return False

    def _switch_target(self, button):
        self._stop_tray()
        self._pending_tray = None
        self._dock_cache.clear()
        self.query = ''
        self.search.set_text('')
        self.selected = None
        self._tray_apps = []
        self._tray_status = 'Подключение к StatusNotifier…' if self._tray_backend == 'sni' else 'Подключение к трею…'
        self.app_heading.set_text('Значки трея' if button.get_active() else 'Приложения')
        if button.get_active():
            self._desktops = {app.app_id.casefold(): app for app in core.list_apps()}
            stop = self._tray_stop = threading.Event()
            def deliver(items):
                GLib.idle_add(self._update_tray, stop, items)
            threading.Thread(target=tray.subscribe, args=(stop, deliver), daemon=True).start()
        self.refresh()

    def _update_tray(self, stop, items):
        if stop.is_set():
            return False
        if self._applying:
            self._pending_tray = (stop, items)
            return False
        apps = tray.live_apps(items or [], core.load_config())
        status = '' if apps else ('Трей пуст' if items is not None else 'Нет связи с треем. Повторяем подключение…')
        if apps == self._tray_apps and status == self._tray_status:
            return False
        previous = self.selected
        self._tray_apps, self._tray_status = apps, status
        self.refresh()
        self._update_tray_status()
        # A status change must not discard a picked file, scale or online results.
        if self.selected:
            self._dock_preview()
        if (previous and self.selected and previous.app_id == self.selected.app_id
                and previous != self.selected and not self.reset_btn.get_visible()):
            self._current = self.selected.icon
            self.name_label.set_text(self.selected.name)
            _show_icon(self.current_image, self._current, self.effect)
            if str(Path(self.icon_entry.get_text()).expanduser()) == previous.icon:
                self.icon_entry.set_text(self._current)
                self._preview()
        return False

    def refresh(self):
        config = core.load_config()
        in_tray = self.use_tray.get_active()
        style = palette.settings(config)
        style['colors'] = palette.effective_colors(style['colors'], style['wallpaper'], self.wallpaper_accent)
        self.effect = style if style['tray' if in_tray else 'dock'] else None
        self._colors = style['colors']
        self.palette_mark.queue_draw()
        enabled = [title for key, (title, _) in palette.TARGETS.items() if style[key]]
        self.palette_btn.set_tooltip_text('Палитра · ' + (' / '.join(enabled) or 'Выключена'))
        self._dock_cache.clear()
        if in_tray:
            config = core.tray_settings(config)
        apps = list(self._tray_apps) if in_tray else core.list_apps()
        self._dock_candidates = list(apps)
        self.placeholder.set_title('Трей' if in_tray else 'Приложения')
        self.placeholder.set_description(self._tray_status if in_tray and not self.query else 'Ничего не найдено')
        q = self.query.strip().lower()
        if q:
            apps = [a for a in apps if studio.matches(a, q)]
        overrides = config.get('overrides', {})
        custom_count = sum(1 for a in apps if core.config_value(overrides, a.app_id))
        if self.custom_only.get_active():
            apps = [a for a in apps if core.config_value(overrides, a.app_id)]
            if not apps and not q:
                self.placeholder.set_description('Своих иконок пока нет')
        apps.sort(key=lambda a: not core.config_value(overrides, a.app_id))
        self.count_label.set_text(str(len(apps)))
        self.custom_only.set_tooltip_text(f'Только свои · {custom_count}')
        self._refreshing = True
        try:
            while True:
                row = self.listbox.get_row_at_index(0)
                if row is None:
                    break
                self.listbox.remove(row)
            selected_row = None
            for app in apps:
                row = Gtk.ListBoxRow()
                row.add_css_class('app-row')
                row.app = app
                hbox = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=12,
                               margin_top=7, margin_bottom=7,
                               margin_start=10, margin_end=10)
                custom = core.config_value(config['overrides'], app.app_id, '')
                hbox.append(icon_widget(custom or app.icon, 34, self.effect))
                vbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2)
                vbox.set_hexpand(True)
                vbox.set_valign(Gtk.Align.CENTER)
                vbox.append(_label(app.name, ('app-name',), ellipsize=True, max_chars=19))
                vbox.append(_label(app.app_id, ('app-caption',), ellipsize=True, max_chars=21))
                hbox.append(vbox)
                capability = getattr(app, 'capability', '')
                if in_tray and self._tray_backend == 'sni' and capability not in ('', 'theme'):
                    badge = _label('только превью', ('warn-badge',), xalign=0.5)
                    badge.set_valign(Gtk.Align.CENTER)
                    badge.set_tooltip_text('Хост трея не даёт заменить эту иконку снаружи')
                    hbox.append(badge)
                elif custom:
                    badge = _label('своя', ('custom-badge',), xalign=0.5)
                    badge.set_valign(Gtk.Align.CENTER)
                    hbox.append(badge)
                row.set_child(hbox)
                self.listbox.append(row)
                if self.selected and app.app_id == self.selected.app_id:
                    selected_row = row
            if selected_row is not None:
                self.selected = selected_row.app
                self.listbox.select_row(selected_row)
            elif apps:
                self.listbox.select_row(self.listbox.get_row_at_index(0))
                self.scrolled.get_vadjustment().set_value(0)
                self._load_selected()
            else:
                self.selected = None
                self._online_generation += 1
                self.stack.set_visible_child_name('placeholder')
        finally:
            self._refreshing = False

    def on_search(self, entry):
        self.query = entry.get_text()
        if self._search_source:
            GLib.source_remove(self._search_source)
        self._search_source = GLib.timeout_add(160, self._debounced_refresh)

    def _debounced_refresh(self):
        self._search_source = None
        if not self._applying:
            self.refresh()
        return False

    def on_row_selected(self, _listbox, row):
        if row is None:
            return
        self.selected = row.app
        if self._refreshing:
            return
        if self.split.get_collapsed():
            self.split.set_show_sidebar(False)
        self.scrolled.get_vadjustment().set_value(0)
        self._load_selected()

    def _load_selected(self):
        app = self.selected
        if app is None:
            return
        config = core.load_config()
        custom = core.config_value(config['overrides'], app.app_id, '')
        if self.variants_tab.get_active():
            self.show_source()
        self.name_label.set_text(app.name)
        self.id_label.set_text(app.app_id)
        self._online_generation += 1
        self._downloading = False
        self._set_busy(False)
        self._loading = True
        if self._preview_timer:
            GLib.source_remove(self._preview_timer)
            self._preview_timer = None
        in_tray = self.use_tray.get_active()
        self.borrow_btn.set_visible(False)
        if in_tray:
            dock_app = self._desktops.get(app.app_id.casefold())
            if dock_app and dock_app.icon:
                source = core.source_for(config, dock_app.app_id) or dock_app.icon
                self._dock_source = source, core.config_value(config['scales'], dock_app.app_id, 2.0
                    if not core.config_value(config['overrides'], dock_app.app_id) else 1.0)
                self.borrow_btn.set_visible(True)
            config = core.tray_settings(config)
            custom = core.config_value(config['overrides'], app.app_id)
        self.apply_btn.set_label('Применить для трея' if in_tray else 'Применить для дока')
        self.reset_btn.set_visible(bool(custom))
        self._current = custom or app.icon
        self._dock_cache.clear()
        _show_icon(self.current_image, self._current, self.effect)
        source = core.source_for(config, app.app_id)
        value = source or self._current
        home = str(Path.home()) + '/'
        self.icon_entry.set_text('~/' + value[len(home):] if value.startswith(home) else value)
        self.icon_entry.set_position(-1)
        self.online_entry.set_text(app.name)
        self.scale.set_value(float(core.config_value(config['scales'], app.app_id, 1.0)))
        self._loading = False
        self._preview()
        self._hits, self._previews = [], []
        self._filter, self._picked_url = '', ''
        self._render_chips()
        self._render_hits()
        self.online_status.set_text('Название, @автор или ссылка на macOSicons')
        self.stack.set_visible_child_name('editor')

    # -- editor actions -----------------------------------------------------

    def on_icon_entry_changed(self, entry):
        if self._preview_timer:
            GLib.source_remove(self._preview_timer)
            self._preview_timer = None
        if not self._loading:
            if self._downloading:
                self._online_generation += 1
                self._downloading = False
                self._set_busy(False, '')
            self._valid = False
            self._update_apply()
            entry.set_tooltip_text(entry.get_text())
            self._preview_timer = GLib.timeout_add(100, self._delayed_preview)

    def _delayed_preview(self):
        self._preview_timer = None
        return self._preview()

    def on_scale_changed(self, scale):
        factor = scale.get_value()
        self.scale_label.set_text(f'{factor * 100:.0f} %')
        self.default_size.set_sensitive(abs(factor - 1) > 0.001)
        if self._preview_frame is not None:
            side = PREVIEW_SIZE * (4 if self.effect else 2) * self.hero_image.get_scale_factor()
            frame = core.scaled_canvas(self._preview_frame, factor, side)
            _show_frame(self.hero_image, frame, self.effect)

        if not self._loading:
            self._dock_preview()

    def _dock_preview(self):
        if not hasattr(self, 'dock_preview') or not self.selected or self._loading:
            return
        dark = self.dock_dark.get_active()
        self.dock_dark.set_icon_name('weather-clear-symbolic' if dark else 'weather-clear-night-symbolic')
        for widget, prefix in [(self.canvas, 'canvas-'), (self.dock_preview, 'dock-')]:
            widget.remove_css_class(prefix + ('light' if dark else 'dark'))
            widget.add_css_class(prefix + ('dark' if dark else 'light'))
        self.dots.queue_draw()
        size = int(self.dock_size.get_value())
        in_tray = self.use_tray.get_active()
        apps = studio.neighbours(self._dock_candidates, self.selected, chosen=self._dock_chosen,
                                 pins=[] if in_tray else self._pins)
        signature = (size, in_tray, self.selected.app_id, tuple(a.app_id for a in apps))
        if self._dock_cache.get('signature') != signature:
            while child := self.dock_preview.get_first_child():
                self.dock_preview.remove(child)
            config = core.load_config()
            scope = core.tray_settings(config) if in_tray else config
            self._dock_cache = {'signature': signature}
            for app in apps:
                icon = core.config_value(scope['overrides'], app.app_id, app.icon)
                image = icon_widget(icon, size, self.effect)
                image.set_tooltip_text(app.name)
                if app.app_id == self.selected.app_id:
                    self._dock_cache['selected'] = image
                    image.add_css_class('active-sample')
                self.dock_preview.append(image)
        selected = self._dock_cache['selected']
        if self._preview_frame is not None:
            frame = core.scaled_canvas(self._preview_frame, self.scale.get_value(), size * 2)
            _show_frame(selected, frame, self.effect)
        else:
            _show_icon(selected, self._current, self.effect)

    def open_library(self, page):
        from .library_dialog import LibraryDialog
        if not self._applying:
            LibraryDialog(self, page).present(self)

    def on_normalize(self, *_):
        try:
            value = library.normalized(self._input)
        except Exception as exc:
            self.toast(str(exc))
            return
        self.icon_entry.set_text(value)
        self.scale.set_value(1)

    def on_favorite(self, *_):
        hit = next((h for h in self._hits if h.download_url == self._picked_url), None)
        value = self.icon_entry.get_text().strip()
        if value != self._picked_path:
            hit = None
        if value.startswith('~/'):
            value = str(Path(value).expanduser())
        # Online selection has already downloaded the full image.
        try:
            if '/' not in value:
                located = core._locate_theme_icon(value)
                if located is None:
                    raise ValueError('Не найдена иконка')
                value = str(located)
            library.favorite(value, hit.title if hit else self.selected.name,
                             hit.download_url if hit else '', hit.subtitle if hit else '')
        except Exception as exc:
            self.toast(str(exc))
            return
        self.toast('Сохранено в избранное')

    def on_apply(self, _btn):
        if not self.selected or not self.apply_btn.get_sensitive():
            return
        app_id = self.selected.app_id
        value = self._input
        scale = self.scale.get_value()
        aliases = tray.aliases(app_id, self.selected.name) if self.use_tray.get_active() else []
        self._applying = True
        self.custom_only.set_sensitive(False)
        self.tabs.set_sensitive(False)
        self.palette_btn.set_sensitive(False)
        self.search.set_sensitive(False)
        self._update_apply()
        self.menu.set_sensitive(False)
        self.stack.set_sensitive(False)
        self.listbox.set_sensitive(False)
        self.apply_btn.set_label('Применяю…')
        threading.Thread(target=self._apply_worker, args=(app_id, value, scale, aliases), daemon=True).start()

    def _apply_worker(self, app_id, value, scale, aliases):
        try:
            if aliases:
                core.set_tray(app_id, value, scale, aliases)
                tray.install()
            else:
                core.set_override(app_id, value, scale)
                palette.ensure_dock()
            error = ''
        except Exception as exc:
            error = str(exc)
        GLib.idle_add(self._apply_done, error)

    def _apply_done(self, error):
        self._applying = False
        if self._pending_tray:
            GLib.idle_add(self._update_tray, *self._pending_tray)
            self._pending_tray = None
        self.custom_only.set_sensitive(True)
        self.tabs.set_sensitive(True)
        self.palette_btn.set_sensitive(True)
        self.search.set_sensitive(True)
        self.menu.set_sensitive(True)
        self.stack.set_sensitive(True)
        self.listbox.set_sensitive(True)
        self.apply_btn.set_label('Применить для трея' if self.use_tray.get_active() else 'Применить для дока')
        self._update_apply()
        if error:
            self.toast('Не удалось применить иконку: ' + error)
            return False
        app = self.selected
        self.refresh()
        if not self.selected or app.app_id != self.selected.app_id:
            return False
        self._current = (core.tray_settings(core.load_config())['overrides'][app.app_id]
                         if self.use_tray.get_active() else self.selected.icon)
        _show_icon(self.current_image, self._current, self.effect)
        self.reset_btn.set_visible(True)
        self._preview()
        self._update_tray_status()
        self.toast('Иконка применена')
        return False

    def on_choose(self, _btn):
        dialog = Gtk.FileDialog()
        dialog.set_title('Выбрать иконку')
        dialog.open(self, None, self._on_file_chosen)

    def _on_file_chosen(self, dialog, result):
        try:
            chosen = dialog.open_finish(result)
        except Exception:
            return
        path = chosen.get_path()
        if path:
            self.show_source()
            self.icon_entry.set_text(path)

    def on_palette(self, _btn):
        from .palette_dialog import PaletteDialog
        self._accent_changed()
        PaletteDialog(self).present(self)

    def on_reset(self, _btn):
        if not self.selected:
            return
        if self.use_tray.get_active():
            core.reset_tray(self.selected.app_id)
            try:
                tray.install()
            except Exception as exc:
                self.toast('Иконка сброшена, трей требует ремонта: ' + str(exc))
                self.refresh()
                self._load_selected()
                self._update_tray_status()
                return
        else:
            core.reset_override(self.selected.app_id)
        self.toast('Иконка сброшена')
        self.refresh()
        self._load_selected()

    def on_reset_all(self, _btn):
        dialog = Adw.AlertDialog.new('Сбросить все иконки?', 'Для всех приложений вернутся прежние иконки.')
        dialog.add_response('cancel', 'Отмена')
        dialog.add_response('reset', 'Сбросить все')
        dialog.set_close_response('cancel')
        dialog.set_default_response('cancel')
        dialog.set_response_appearance('reset', Adw.ResponseAppearance.DESTRUCTIVE)
        dialog.connect('response', self._confirm_reset)
        dialog.present(self)

    def _confirm_reset(self, _dialog, response):
        if response != 'reset':
            return
        core.reset_all()
        try:
            tray.install()
        except Exception as exc:
            self.toast('Иконки сброшены, трей требует ремонта: ' + str(exc))
        else:
            self.toast('Все иконки сброшены')
        self.refresh()
        if self.selected:
            self._load_selected()

    def on_import(self, _btn):
        try:
            count = core.import_shima()
        except Exception as exc:
            self.toast('Ошибка импорта: ' + str(exc))
            return
        self.toast('Импортировано: ' + str(count))
        self.refresh()
        if self.selected:
            self._load_selected()

    # -- online search ------------------------------------------------------

    def on_pack(self, _button, name):
        self.author_menu.popdown()
        self.online_entry.set_text('@' + name)
        self.on_online_search()

    def on_online_search(self, _widget=None):
        if self._downloading:
            return
        query = self.online_entry.get_text().strip()
        if len(query) < 2 and self.selected:
            query = self.selected.name
            self.online_entry.set_text(query)
        if len(query) < 2:
            self.toast('Введите название')
            return
        self._online_generation += 1
        generation = self._online_generation
        self._set_busy(True, 'Поиск…')
        threading.Thread(target=self._online_search_worker,
                         args=(query, generation), daemon=True).start()

    def _online_search_worker(self, query, generation):
        from concurrent.futures import ThreadPoolExecutor
        hits = providers.search_all(query)
        if generation != self._online_generation:
            return

        def preview_path(hit):
            if generation != self._online_generation:
                return ''
            try:
                return str(core.download_url(hit.preview_url, timeout=8))
            except Exception:
                return ''

        # Show the catalog even if an image server takes time to respond.
        GLib.idle_add(self._show_online_hits, generation, hits, [''] * len(hits))
        with ThreadPoolExecutor(max_workers=12) as pool:
            from concurrent.futures import as_completed
            pending = {pool.submit(preview_path, h): i for i, h in enumerate(hits)}
            for future in as_completed(pending):
                if generation != self._online_generation:
                    return
                GLib.idle_add(self._preview_ready, generation, pending[future], future.result())

    def _preview_ready(self, generation, index, path):
        if generation == self._online_generation and path:
            self._previews[index] = path
            image = self._tiles.get(self._hits[index].download_url)
            if image is not None:
                image.set_from_file(path)
        return False

    def _show_online_hits(self, generation, hits, previews):
        if generation != self._online_generation:
            return False
        self._hits, self._previews = hits, previews
        self._filter, self._picked_url = '', ''
        self._set_busy(False)
        if not hits:
            self.online_status.set_text('Нет результатов')
        else:
            self.online_status.set_text(f'Найдено иконок: {len(hits)}')
        self._render_chips()
        self._render_hits()
        return False

    def _render_chips(self):
        while True:
            child = self.chips_box.get_first_child()
            if child is None:
                break
            self.chips_box.remove(child)
        if not self._hits:
            return
        present = []
        for hit in self._hits:
            if hit.provider not in present:
                present.append(hit.provider)
        group = None
        for provider in [''] + present:
            label = 'Все' if not provider else providers.PROVIDER_LABELS.get(provider, provider)
            chip = Gtk.ToggleButton(label=label)
            chip.add_css_class('chip')
            if group is None:
                group = chip
            else:
                chip.set_group(group)
            chip.set_active(provider == self._filter)
            chip.connect('toggled', self._on_chip_toggled, provider)
            self.chips_box.append(chip)

    def _on_chip_toggled(self, chip, provider):
        if chip.get_active():
            self._filter = provider
            self._render_hits()

    def _render_hits(self):
        while True:
            child = self.online_flow.get_first_child()
            if child is None:
                break
            self.online_flow.remove(child)
        self._card_buttons = []
        self._tiles = {}
        for hit, preview in zip(self._hits, self._previews):
            if self._filter and hit.provider != self._filter:
                continue
            btn = Gtk.Button()
            btn.add_css_class('icon-card')
            if hit.download_url == self._picked_url:
                btn.add_css_class('picked')
            btn.set_tooltip_text(hit.subtitle or hit.provider_label)
            vbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=5)
            tile = Gtk.Box()
            tile.add_css_class('mini-tile')
            tile.set_halign(Gtk.Align.CENTER)
            if preview:
                img = Gtk.Image.new_from_file(preview)
                img.set_pixel_size(72)
            else:
                img = Gtk.Image.new_from_icon_name('image-missing-symbolic')
                img.set_pixel_size(72)
            self._tiles[hit.download_url] = img
            tile.append(img)
            vbox.append(tile)
            title = _label(hit.title, ('caption', 'heading'), xalign=0.5,
                           ellipsize=True, max_chars=16)
            vbox.append(title)
            caption = hit.subtitle if hit.provider == 'macosicons' else hit.provider_label
            badge = _label(caption, ('provider-badge',), xalign=0.5, ellipsize=True, max_chars=15)
            badge.set_halign(Gtk.Align.CENTER)
            vbox.append(badge)
            btn.set_child(vbox)
            btn.connect('clicked', lambda _b, h=hit: self.on_online_pick(h))
            self.online_flow.append(btn)
            self._card_buttons.append((hit.download_url, btn))

    def on_online_pick(self, hit):
        self._online_generation += 1
        self._downloading = True
        self._update_apply()
        self._picked_url = hit.download_url
        for url, btn in self._card_buttons:
            if url == hit.download_url:
                btn.add_css_class('picked')
            else:
                btn.remove_css_class('picked')
        self._set_busy(True, 'Загрузка…')
        threading.Thread(target=self._online_pick_worker, args=(hit, self._online_generation), daemon=True).start()

    def _online_pick_worker(self, hit, generation):
        path = providers.download_hit(hit)
        GLib.idle_add(self._online_pick_done, generation, hit, str(path) if path else '')

    def _online_pick_done(self, generation, hit, path):
        if generation != self._online_generation:
            return False
        self._downloading = False
        self._update_apply()
        self._set_busy(False)
        if not path:
            self.online_status.set_text('Не удалось загрузить иконку.')
            self.toast('Ошибка загрузки: ' + hit.title)
            return False
        self._picked_path = path
        self.show_source()
        self.icon_entry.set_text(path)
        self.scrolled.get_vadjustment().set_value(0)
        self.online_status.set_text(f'Выбрано: {hit.title}')
        return False


class App(Adw.Application):
    def __init__(self):
        super().__init__(application_id='io.github.othori.iconize',
                         flags=Gio.ApplicationFlags.FLAGS_NONE)
        self.window = None

    def do_activate(self):
        if not self.window:
            try:
                errors = core.sync()
                self.window = MainWindow(self)
            except (ValueError, OSError) as exc:
                self.window = Adw.ApplicationWindow(application=self, title='Iconize')
                page = Adw.StatusPage(title='Не удалось открыть настройки',
                                      description=str(exc), icon_name='dialog-warning-symbolic')
                self.window.set_content(page)
            else:
                if errors:
                    self.window.toast('Ошибка синхронизации: ' + errors[0])
        self.window.present()


def run_gui():
    app = App()
    return app.run(None)
