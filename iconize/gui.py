'''GTK4/Adwaita interface for Iconize.'''
from __future__ import annotations

import threading
from pathlib import Path

import gi

gi.require_version('Gtk', '4.0')
gi.require_version('Adw', '1')
from gi.repository import Adw, Gdk, Gio, GLib, Gtk, Pango

from . import core, palette, providers, tray, library

CSS = '''
/* Follow the desktop palette, including dark and high contrast themes. */
.sidebar-pane { background: @sidebar_bg_color; color: @sidebar_fg_color; }
list.navigation-sidebar { background: transparent; padding: 4px 8px; }
list.navigation-sidebar row { border-radius: 10px; margin: 1px 0; padding: 0; }
list.navigation-sidebar row:selected { background: color-mix(in srgb, var(--accent-color) 14%, transparent); }
.custom-mark { color: var(--accent-color); }
.editor-group {
  background: @card_bg_color;
  color: @card_fg_color;
  border-radius: 16px;
  border: 1px solid alpha(currentColor, 0.10);
}
.preview {
  background: alpha(currentColor, 0.035);
  border-bottom: 1px solid alpha(currentColor, 0.08);
  border-radius: 16px 16px 0 0;
  padding: 12px 0 16px;
}
.preview-arrow { opacity: 0.45; }
.scale-value { font-feature-settings: "tnum"; font-weight: 600; }
button.icon-card { border-radius: 12px; padding: 10px 4px; background: @card_bg_color; }
button.icon-card:hover { background: color-mix(in srgb, var(--accent-color) 8%, transparent); }
button.icon-card.picked { box-shadow: inset 0 0 0 2px var(--accent-color); }
.provider-badge { opacity: 0.72; font-size: 0.9em; }
.dock-preview { padding: 14px; border-radius: 16px; }
.dock-dark { background: #202126; }
.dock-light { background: #eeeeef; }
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


PREVIEW_SIZE = 136


class MainWindow(Adw.ApplicationWindow):
    def __init__(self, app):
        super().__init__(application=app)
        _load_css()
        self.set_title('Iconize')
        self.set_default_size(1000, 740)
        self.selected = None
        self.query = ''
        self._tray_stop = None
        self._pending_tray = None
        self._tray_apps = []
        self._tray_status = ''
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
        header.set_title_widget(Adw.WindowTitle(title='Iconize'))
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
        self.palette_btn = Gtk.Button(label='Палитра')
        self.palette_btn.set_tooltip_text('Цвета дока, трея и виджетов Iris')
        self.palette_btn.connect('clicked', self.on_palette)
        header.pack_end(self.palette_btn)
        collections = Gtk.Button(label='Наборы')
        collections.connect('clicked', lambda *_: self.open_library('packs'))
        header.pack_start(collections)
        for title, page in [('Несколько приложений…', 'batch'), ('История…', 'history'), ('Избранное…', 'favorites')]:
            button = Gtk.Button(label=title)
            button.connect('clicked', lambda b, p=page: (popover.popdown(), self.open_library(p)))
            actions.append(button)
        toolbar.add_top_bar(header)

        main = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL)
        toolbar.set_content(main)
        main.append(self._build_sidebar())
        main.append(Gtk.Separator(orientation=Gtk.Orientation.VERTICAL))
        main.append(self._build_content())
        try:
            file = Gio.File.new_for_path(str(palette.wallpaper_path()))
            self._accent_monitor = file.monitor_file(Gio.FileMonitorFlags.NONE, None)
        except GLib.Error:
            self._accent_monitor = None
        else:
            self._accent_monitor.connect('changed', self._accent_changed)
            self.connect('close-request', self._stop_monitor)
        self.wallpaper_accent = palette.wallpaper_accent()
        self.refresh()

    # -- layout -------------------------------------------------------------

    def _build_sidebar(self):
        sidebar = _column(6)
        sidebar.add_css_class('sidebar-pane')
        sidebar.set_hexpand(False)
        sidebar.set_size_request(284, -1)
        heading = Gtk.Box(spacing=8, margin_start=18, margin_end=18, margin_top=14)
        title = _label('Приложения', ('title-3',))
        title.set_hexpand(True)
        heading.append(title)
        self.count_label = _label('', ('dim-label',))
        heading.append(self.count_label)
        sidebar.append(heading)
        self.app_heading = title
        tabs = Gtk.Box(homogeneous=True, hexpand=True)
        tabs.add_css_class('linked')
        dock = Gtk.ToggleButton(label='Док', active=True)
        self.use_tray = Gtk.ToggleButton(label='Трей')
        self.use_tray.set_group(dock)
        tabs.append(dock)
        tabs.append(self.use_tray)
        self.tabs = tabs
        tabs.set_margin_start(14)
        tabs.set_margin_end(14)
        tabs.set_margin_top(6)
        self.use_tray.set_sensitive(tray.supported())
        self.use_tray.set_tooltip_text('Значки запущенных приложений в Ryoku Iris')
        self.use_tray.connect('toggled', self._switch_target)
        sidebar.append(tabs)
        self.search = Gtk.SearchEntry(placeholder_text='Поиск приложений…',
                                      margin_start=14, margin_end=14, margin_top=6)
        self.search.connect('search-changed', self.on_search)
        sidebar.append(self.search)
        scrolled = Gtk.ScrolledWindow(vexpand=True)
        scrolled.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
        self.listbox = Gtk.ListBox(selection_mode=Gtk.SelectionMode.SINGLE)
        self.listbox.add_css_class('navigation-sidebar')
        self.listbox.set_placeholder(_label('Ничего не найдено', ('dim-label',), xalign=0.5))
        self.listbox.connect('row-selected', self.on_row_selected)
        scrolled.set_child(self.listbox)
        sidebar.append(scrolled)
        return sidebar

    def _build_content(self):
        self.scrolled = Gtk.ScrolledWindow(hexpand=True, vexpand=True)
        self.scrolled.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
        clamp = Adw.Clamp(maximum_size=712, tightening_threshold=520)
        self.stack = Gtk.Stack(vhomogeneous=False)
        placeholder = Adw.StatusPage(icon_name='image-x-generic-symbolic', title='Приложения',
                                     description='Нет выбранного приложения')
        self.placeholder = placeholder
        self.stack.add_named(placeholder, 'placeholder')
        self.stack.add_named(self._build_editor(), 'editor')
        clamp.set_child(self.stack)
        self.scrolled.set_child(clamp)
        return self.scrolled

    def _build_editor(self):
        editor = _column(18, 24)
        heading = Gtk.Box(spacing=12)
        title = _column(4)
        title.set_hexpand(True)
        self.name_label = _label('', ('title-1',), ellipsize=True)
        self.id_label = _label('', ('dim-label',), ellipsize=True)
        title.append(self.name_label)
        title.append(self.id_label)
        heading.append(title)
        self.reset_btn = Gtk.Button(label='Вернуть исходную', valign=Gtk.Align.CENTER)
        self.reset_btn.connect('clicked', self.on_reset)
        heading.append(self.reset_btn)
        editor.append(heading)
        group = _column(0)
        group.add_css_class('editor-group')
        preview = Gtk.Box(homogeneous=False)
        preview.add_css_class('preview')
        self.current_image = Gtk.Image(pixel_size=PREVIEW_SIZE)
        self.hero_image = Gtk.Image(pixel_size=PREVIEW_SIZE)
        for image, label in [(self.current_image, 'Сейчас'), (self.hero_image, 'После применения')]:
            column = _column(4)
            column.set_hexpand(True)
            tile = Gtk.CenterBox(height_request=PREVIEW_SIZE, width_request=PREVIEW_SIZE)
            tile.set_center_widget(image)
            column.append(tile)
            column.append(_label(label, ('dim-label',), xalign=0.5))
            preview.append(column)
            if image is self.current_image:
                arrow = Gtk.Image(icon_name='go-next-symbolic', pixel_size=20, margin_bottom=22)
                arrow.add_css_class('preview-arrow')
                preview.append(arrow)
        group.append(preview)

        controls = _column(12, 18)
        controls.append(_label('Источник иконки', ('heading',)))
        file_row = Gtk.Box(spacing=8)
        self.icon_entry = Gtk.Entry(placeholder_text='Путь, ссылка или имя из темы', hexpand=True)
        self.icon_entry.connect('changed', self.on_icon_entry_changed)
        file_row.append(self.icon_entry)
        choose_btn = Gtk.Button(label='Выбрать файл…')
        choose_btn.connect('clicked', self.on_choose)
        file_row.append(choose_btn)
        controls.append(file_row)
        tools = Gtk.Box(spacing=8)
        for title, callback in [('Выровнять размер', self.on_normalize), ('В избранное', self.on_favorite), ('Избранное…', lambda *_: self.open_library('favorites'))]:
            button = Gtk.Button(label=title)
            button.connect('clicked', callback)
            tools.append(button)
        controls.append(tools)
        scale_row = Gtk.Box(spacing=10)
        scale_row.append(_label('Размер', ('heading',)))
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
        controls.append(Gtk.Separator())
        btn_row = Gtk.Box(spacing=12)
        self.status_label = _label('', ('dim-label',))
        self.status_label.set_hexpand(True)
        self.status_label.set_ellipsize(Pango.EllipsizeMode.END)
        self.status_label.set_max_width_chars(36)
        btn_row.append(self.status_label)
        self.apply_btn = Gtk.Button(label='Применить', valign=Gtk.Align.CENTER)
        self.apply_btn.add_css_class('suggested-action')
        self.apply_btn.add_css_class('pill')
        self.apply_btn.connect('clicked', self.on_apply)
        btn_row.append(self.apply_btn)
        controls.append(btn_row)
        group.append(controls)
        editor.append(group)
        dock_controls = Gtk.Box(spacing=8)
        dock_controls.append(_label('Превью', ('heading',)))
        self.dock_dark = Gtk.ToggleButton(label='Тёмный фон', active=True)
        self.dock_dark.connect('toggled', lambda *_: self._dock_preview())
        dock_controls.append(self.dock_dark)
        choose_dock = Gtk.Button(label='Состав…')
        choose_dock.connect('clicked', lambda *_: self.open_library('preview'))
        dock_controls.append(choose_dock)
        self.dock_size = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, 24, 72, 4)
        self.dock_size.set_value(48)
        self.dock_size.set_hexpand(True)
        self.dock_size.connect('value-changed', lambda *_: self._dock_preview())
        dock_controls.append(self.dock_size)
        editor.append(dock_controls)
        self.dock_preview = Gtk.Box(spacing=10, halign=Gtk.Align.CENTER)
        self.dock_preview.add_css_class('dock-preview')
        editor.append(self.dock_preview)

        online = _column(10)
        online.set_margin_top(6)
        online.append(_label('Поиск иконок', ('title-3',)))
        online_row = Gtk.Box(spacing=8)
        self.online_entry = Gtk.Entry(placeholder_text='Название приложения, например Telegram')
        self.online_entry.set_hexpand(True)
        self.online_entry.connect('activate', self.on_online_search)
        online_row.append(self.online_entry)
        self.online_btn = Gtk.Button(label='Найти')
        self.online_btn.connect('clicked', self.on_online_search)
        online_row.append(self.online_btn)
        self.author_menu = Gtk.MenuButton(label='Авторы')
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
        editor.append(online)
        return editor

    # -- helpers ------------------------------------------------------------

    def toast(self, message):
        self.toast_overlay.add_toast(Adw.Toast.new(message))

    def _preview(self):
        self._preview_timer = None
        value = self.icon_entry.get_text().strip()
        self._input = value
        self._valid = False
        self._preview_frame = None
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
        self.apply_btn.set_sensitive(self._valid and not self._applying and not self._downloading)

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
        if self._tray_stop:
            self._tray_stop.set()
            self._tray_stop = None
        return False

    def _switch_target(self, button):
        self._stop_tray()
        self.query = ''
        self.search.set_text('')
        self.selected = None
        self._tray_apps = []
        self._tray_status = 'Подключение к Ryoku…'
        self.app_heading.set_text('Значки трея' if button.get_active() else 'Приложения')
        if button.get_active():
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
        status = 'Трей пуст' if items is not None else 'Нет связи с Ryoku. Повторяем подключение…'
        if apps == self._tray_apps and status == self._tray_status:
            return False
        previous = self.selected
        self._tray_apps, self._tray_status = apps, status
        self.refresh()
        # A status change must not discard a picked file, scale or online results.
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
        self.palette_btn.set_label('Палитра · Вкл' if any(style[k] for k in palette.TARGETS) else 'Палитра')
        if in_tray:
            config = core.tray_settings(config)
        apps = list(self._tray_apps) if in_tray else core.list_apps()
        self._dock_candidates = list(apps)
        self.placeholder.set_title('Трей' if in_tray else 'Приложения')
        self.placeholder.set_description(self._tray_status if in_tray and not self.query else 'Ничего не найдено')
        q = self.query.strip().lower()
        if q:
            apps = [a for a in apps if q in a.name.lower() or q in a.app_id.lower()]
        apps.sort(key=lambda a: not core.config_value(config['overrides'], a.app_id))
        self.count_label.set_text(str(len(apps)))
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
                hbox.append(icon_widget(custom or app.icon, 36, self.effect if in_tray else None))
                vbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2)
                vbox.set_hexpand(True)
                vbox.set_valign(Gtk.Align.CENTER)
                vbox.append(_label(app.name, ('heading',), ellipsize=True, max_chars=19))
                vbox.append(_label(app.app_id, ('dim-label', 'caption'), ellipsize=True, max_chars=21))
                hbox.append(vbox)
                if custom:
                    badge = Gtk.Image(icon_name='object-select-symbolic', tooltip_text='Своя иконка')
                    badge.add_css_class('custom-mark')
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
        self.scrolled.get_vadjustment().set_value(0)
        self._load_selected()

    def _load_selected(self):
        app = self.selected
        if app is None:
            return
        config = core.load_config()
        custom = core.config_value(config['overrides'], app.app_id, '')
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
        if in_tray:
            config = core.tray_settings(config)
            custom = config['overrides'].get(app.app_id, '')
        self.apply_btn.set_label('Применить для трея' if in_tray else 'Применить для дока')
        self.reset_btn.set_visible(bool(custom))
        self._current = custom or app.icon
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
            self._preview_timer = GLib.timeout_add(100, self._preview)

    def on_scale_changed(self, scale):
        factor = scale.get_value()
        self.scale_label.set_text(f'{factor * 100:.0f} %')
        self.default_size.set_sensitive(abs(factor - 1) > 0.001)
        if self._preview_frame is not None:
            side = PREVIEW_SIZE * (4 if self.effect else 2) * self.hero_image.get_scale_factor()
            frame = core.scaled_canvas(self._preview_frame, factor, side)
            _show_frame(self.hero_image, frame, self.effect)

        self._dock_preview()

    def _dock_preview(self):
        if not hasattr(self, 'dock_preview') or not self.selected:
            return
        while self.dock_preview.get_first_child():
            self.dock_preview.remove(self.dock_preview.get_first_child())
        self.dock_preview.remove_css_class('dock-light' if self.dock_dark.get_active() else 'dock-dark')
        self.dock_preview.add_css_class('dock-dark' if self.dock_dark.get_active() else 'dock-light')
        size = int(self.dock_size.get_value())
        apps = getattr(self, '_dock_candidates', [])
        chosen = getattr(self, '_dock_chosen', None)
        others = [a for a in apps if a.app_id != self.selected.app_id and (chosen is None or a.app_id in chosen)][:6]
        others.insert(min(2, len(others)), self.selected)
        config = core.load_config()
        scope = core.tray_settings(config) if self.use_tray.get_active() else config
        for app in others:
            image = icon_widget(scope['overrides'].get(app.app_id, app.icon), size, self.effect)
            image.set_tooltip_text(app.name)
            if app.app_id == self.selected.app_id and self._preview_frame is not None:
                _show_frame(image, core.scaled_canvas(self._preview_frame, self.scale.get_value(), size * 2), self.effect)
            self.dock_preview.append(image)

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
                tray.install()
                core.set_tray(app_id, value, scale, aliases)
            else:
                core.set_override(app_id, value, scale)
            error = ''
        except Exception as exc:
            error = str(exc)
        GLib.idle_add(self._apply_done, error)

    def _apply_done(self, error):
        self._applying = False
        if self._pending_tray:
            GLib.idle_add(self._update_tray, *self._pending_tray)
            self._pending_tray = None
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
            chip.add_css_class('pill')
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
