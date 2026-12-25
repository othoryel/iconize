"""Palette editor with a local preview. Only Apply writes to the shell."""
import threading

from gi.repository import Adw, Gdk, GLib, Gtk

from . import core, palette
from .gui import _column, _label, _sample_frame, _show_frame


class PaletteDialog(Adw.Dialog):
    def __init__(self, window):
        super().__init__(title='Палитра иконок', content_width=532, content_height=700)
        self.window = window
        config = core.load_config()
        current = palette.settings(config)
        self.colors = current['colors']
        view = Adw.ToolbarView()
        self.set_child(view)
        self.view = view
        header = Adw.HeaderBar(show_end_title_buttons=False)
        cancel = Gtk.Button(label='Отмена')
        cancel.connect('clicked', lambda *_: self.close())
        header.pack_start(cancel)
        apply = Gtk.Button(label='Применить')
        apply.add_css_class('suggested-action')
        apply.connect('clicked', self._apply)
        header.pack_end(apply)
        view.add_top_bar(header)
        scroll = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER)
        view.set_content(scroll)
        body = _column(16, 18)
        scroll.set_child(body)

        targets = Adw.PreferencesGroup(title='Где применять')
        self.toggle_all = Gtk.Button(label='Выбрать всё')
        self.toggle_all.add_css_class('flat')
        self.toggle_all.connect('clicked', self._toggle_all)
        targets.set_header_suffix(self.toggle_all)
        self.available = set()
        self.switches = {}
        for key, (title, path) in palette.TARGETS.items():
            row = Adw.SwitchRow(title=title, active=current[key])
            if key == 'panel':
                row.set_subtitle('Все текущие и новые виджеты панели')
            if palette.available(path):
                self.available.add(key)
            else:
                row.set_sensitive(current[key])
                row.set_subtitle('Не найден модуль оболочки')
            targets.add(row)
            self.switches[key] = row
            row.connect('notify::active', self._update_targets)
        self._update_targets()

        section = _column(10)
        source = Adw.PreferencesGroup()
        self.wallpaper = Adw.SwitchRow(title='Акцент от обоев', active=current['wallpaper'])
        self.wallpaper.connect('notify::active', self.update_accent)
        source.add(self.wallpaper)

        heading = Gtk.Box(spacing=6)
        title = _label('От теней к свету', ('heading',))
        title.set_hexpand(True)
        heading.append(title)
        presets = Gtk.MenuButton(label='Готовые палитры')
        presets.add_css_class('flat')
        menu = Gtk.Popover()
        options = _column(2)
        for label, colors in palette.PRESETS.items():
            button = Gtk.Button()
            row = Gtk.Box(spacing=10)
            sample = Gtk.DrawingArea(content_width=78, content_height=16, valign=Gtk.Align.CENTER)
            sample.set_draw_func(self._draw_strip, colors)
            sample.add_css_class('palette-strip')
            sample.set_overflow(Gtk.Overflow.HIDDEN)
            row.append(sample)
            row.append(_label(label))
            button.set_child(row)
            button.add_css_class('flat')
            button.connect('clicked', lambda _, c=colors: (menu.popdown(), self._set_colors(c)))
            options.append(button)
        menu.set_child(options)
        presets.set_popover(menu)
        heading.append(presets)
        section.append(heading)
        self.swatches = Gtk.Box(spacing=6, hexpand=True, homogeneous=True)
        actions = Gtk.Box(spacing=6)
        actions.append(self.swatches)
        self.remove = Gtk.Button(icon_name='list-remove-symbolic', tooltip_text='Убрать последний цвет')
        self.remove.connect('clicked', lambda *_: self._set_colors(self.colors[:-1]))
        self.add = Gtk.Button(icon_name='list-add-symbolic', tooltip_text='Добавить цвет')
        self.add.connect('clicked', self._add)
        self.flip = Gtk.Button(icon_name='object-flip-horizontal-symbolic', tooltip_text='Развернуть палитру')
        self.flip.connect('clicked', lambda *_: self._set_colors(self.colors[::-1]))
        for action in (self.remove, self.add, self.flip):
            actions.append(action)
        section.append(actions)
        self.strip = Gtk.DrawingArea(content_height=14)
        self.strip.set_draw_func(self._draw_strip, None)
        self.strip.add_css_class('palette-strip')
        self.strip.set_overflow(Gtk.Overflow.HIDDEN)
        section.append(self.strip)
        mode = source
        self.discrete = Adw.SwitchRow(title='Только выбранные цвета',
                                      subtitle='Сплошные цвета со сглаженными краями', active=current['discrete'])
        self.discrete.connect('notify::active', self._preview)
        mode.add(self.discrete)
        section.append(mode)


        preview = _column(8)

        samples = Gtk.Box(spacing=8, homogeneous=True)
        samples.add_css_class('palette-samples')
        samples.add_css_class('canvas-dark' if window.dock_dark.get_active() else 'canvas-light')
        samples.set_margin_bottom(4)
        self.samples = []
        values = [getattr(window, '_current', '')]
        values.extend(config.get('trayIcons', {}).get('overrides', {}).values())
        values.extend(a.icon for a in window._tray_apps)
        values.extend(config['overrides'].values())
        values.extend(['iconize', 'discord', 'steam', 'folder', 'utilities-terminal'])
        for value in dict.fromkeys(values):
            if not value:
                continue
            try:
                frame = _sample_frame(value, 56)
            except (OSError, ValueError, ImportError):
                continue
            image = Gtk.Image(pixel_size=48, margin_top=12, margin_bottom=12)
            self.samples.append((frame, image))
            samples.append(image)
            if len(self.samples) == 5:
                break
        preview.append(samples)
        body.append(preview)
        body.append(section)
        body.append(targets)
        self.error = _label('', ('error',))
        self.error.set_wrap(True)
        self.error.set_visible(False)
        error_box = Gtk.Box(margin_start=18, margin_end=18, margin_bottom=8)
        error_box.append(self.error)
        view.add_bottom_bar(error_box)
        self._set_colors(self.colors)

    def _update_targets(self, *_):
        active = all(self.switches[key].get_active() for key in self.available)
        self.toggle_all.set_sensitive(bool(self.available))
        self.toggle_all.set_label('Отключить всё' if active and self.available else 'Выбрать всё')

    def _toggle_all(self, *_):
        enable = not all(self.switches[key].get_active() for key in self.available)
        for key in self.available:
            self.switches[key].set_active(enable)

    def _draw_strip(self, _area, cr, width, height, preset):
        import cairo
        colors = preset or self._effective()
        gradient = cairo.LinearGradient(0, 0, width, 0)
        for i, value in enumerate(colors):
            color = Gdk.RGBA()
            color.parse(value)
            if preset or self.discrete.get_active():
                cr.set_source_rgb(color.red, color.green, color.blue)
                cr.rectangle(round(width * i / len(colors)), 0, width / len(colors) + 1, height)
                cr.fill()
            else:
                gradient.add_color_stop_rgb(i / (len(colors) - 1), color.red, color.green, color.blue)
        if not preset and not self.discrete.get_active():
            cr.set_source(gradient)
            cr.paint()

    def _effective(self):
        return palette.effective_colors(self.colors, self.wallpaper.get_active(),
                                        self.window.wallpaper_accent)

    def update_accent(self, *_):
        auto = self.wallpaper.get_active()
        accent = self.window.wallpaper_accent
        if not auto:
            message = 'Автоматически менять первый цвет палитры'
        elif accent:
            message = f'Первый цвет · {accent} · Ryoku'
        else:
            message = 'Ждём цвет от Ryoku. Пока используется ручной цвет'
        self.wallpaper.set_subtitle(message)
        self.flip.set_sensitive(not auto)
        first = self.swatches.get_first_child()
        color = self._effective()[0]
        rgba = Gdk.RGBA()
        rgba.parse(color)
        # A disabled GTK swatch dims the actual colour. Block input instead.
        first.set_can_focus(not auto)
        first.set_can_target(not auto)
        first.set_rgba(rgba)
        first.set_tooltip_text('Акцент от обоев · ' + color if auto and accent else color)
        self._preview()

    def _add(self, *_):
        a, b = self._effective()[-2:]
        mid = '#' + ''.join(f'{(int(a[i:i+2],16)+int(b[i:i+2],16))//2:02X}' for i in (1, 3, 5))
        self._set_colors(self.colors[:-1] + [mid, b])

    def _set_colors(self, colors):
        self.colors = list(colors)
        while child := self.swatches.get_first_child():
            self.swatches.remove(child)
        self.remove.set_sensitive(len(colors) > 2)
        self.add.set_sensitive(len(colors) < 5)
        for index, value in enumerate(colors):
            rgba = Gdk.RGBA()
            rgba.parse(value)
            dialog = Gtk.ColorDialog(title='Цвет палитры', with_alpha=False)
            button = Gtk.ColorDialogButton(dialog=dialog, rgba=rgba, tooltip_text=value)
            button.connect('notify::rgba', self._changed, index)
            self.swatches.append(button)
        self.update_accent()

    def _changed(self, button, _prop, index):
        if index == 0 and self.wallpaper.get_active():
            return
        c = button.get_rgba()
        self.colors[index] = '#' + ''.join(f'{round(x * 255):02X}' for x in (c.red, c.green, c.blue))
        button.set_tooltip_text(self.colors[index])
        self._preview()

    def _preview(self, *_):
        self.strip.queue_draw()
        effect = dict(colors=self._effective(), discrete=self.discrete.get_active())
        for frame, image in self.samples:
            _show_frame(image, frame, effect)

    def _apply(self, *_):
        value = {key: row.get_active() for key, row in self.switches.items()}
        value.update(colors=self.colors, discrete=self.discrete.get_active(), wallpaper=self.wallpaper.get_active())
        self.view.set_sensitive(False)
        self.error.set_visible(False)
        self.set_can_close(False)
        threading.Thread(target=self._save, args=(value,), daemon=True).start()

    def _save(self, value):
        try:
            palette.apply(value, reload=True)
        except Exception as exc:
            GLib.idle_add(self._finished, value, str(exc))
        else:
            GLib.idle_add(self._finished, value, '')

    def _finished(self, value, error):
        self.view.set_sensitive(True)
        self.set_can_close(True)
        if error:
            self.error.set_text(error)
            self.error.set_visible(True)
            return False
        self.close()
        self.window.refresh_palette()
        self.window._update_tray_status()
        self.window.toast('Палитра применена' if any(value[k] for k in palette.TARGETS) else 'Палитра выключена')
        return False
