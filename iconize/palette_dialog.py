"""Palette editor with a local preview. Only Apply writes to the shell."""
from gi.repository import Adw, Gdk, Gtk

from . import core, palette
from .gui import _column, _label, _sample_frame, _show_frame


class PaletteDialog(Adw.Dialog):
    def __init__(self, window):
        super().__init__(title='Палитра иконок', content_width=464, content_height=710)
        self.window = window
        config = core.load_config()
        current = palette.settings(config)
        self.colors = current['colors']
        view = Adw.ToolbarView()
        self.set_child(view)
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
        body = _column(16, 20)
        scroll.set_child(body)

        targets = Adw.PreferencesGroup(title='Где применять')
        self.switches = {}
        for key, (title, path) in palette.TARGETS.items():
            row = Adw.SwitchRow(title=title, active=current[key])
            if key == 'panel':
                row.set_subtitle('Все текущие и новые виджеты панели')
            if not (palette.root() / path).is_file():
                row.set_sensitive(current[key])
                row.set_subtitle('Не найден модуль Ryoku ' + ('Python' if key == 'dock' else 'Iris'))
            targets.add(row)
            self.switches[key] = row
        body.append(targets)

        section = _column(10)
        source = Adw.PreferencesGroup()
        self.wallpaper = Adw.SwitchRow(title='Акцент от обоев', active=current['wallpaper'])
        self.wallpaper.connect('notify::active', self.update_accent)
        source.add(self.wallpaper)
        section.append(source)
        heading = Gtk.Box(spacing=6)
        title = _label('От теней к свету', ('heading',))
        title.set_hexpand(True)
        heading.append(title)
        presets = Gtk.MenuButton(label='Наборы')
        menu = Gtk.Popover()
        options = _column(2)
        for label, colors in palette.PRESETS.items():
            button = Gtk.Button(label=label)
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
        self.flip = Gtk.Button(label='⇄', tooltip_text='Развернуть палитру')
        self.flip.connect('clicked', lambda *_: self._set_colors(self.colors[::-1]))
        for action in (self.remove, self.add, self.flip):
            actions.append(action)
        section.append(actions)
        mode = Adw.PreferencesGroup()
        self.discrete = Adw.SwitchRow(title='Только выбранные цвета',
                                      subtitle='Сплошные цвета со сглаженными краями', active=current['discrete'])
        self.discrete.connect('notify::active', self._preview)
        mode.add(self.discrete)
        section.append(mode)
        body.append(section)

        preview = _column(8)
        preview.append(_label('Предпросмотр', ('heading',)))
        samples = Gtk.Box(spacing=8, homogeneous=True)
        samples.add_css_class('editor-group')
        self.samples = []
        values = [getattr(window, '_current', '')]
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
        self.error = _label('', ('error',))
        self.error.set_wrap(True)
        self.error.set_visible(False)
        body.append(self.error)
        self._set_colors(self.colors)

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
        effect = dict(colors=self._effective(), discrete=self.discrete.get_active())
        for frame, image in self.samples:
            _show_frame(image, frame, effect)

    def _apply(self, *_):
        value = {key: row.get_active() for key, row in self.switches.items()}
        value.update(colors=self.colors, discrete=self.discrete.get_active(), wallpaper=self.wallpaper.get_active())
        try:
            changed = palette.apply(value)
        except (ValueError, OSError) as exc:
            self.error.set_text(str(exc))
            self.error.set_visible(True)
            return
        self.close()
        self.window.refresh_palette()
        if changed:
            self.window.toast('Палитра сохранена. Перезагрузите Ryoku командой ryoku-shell reload')
        else:
            self.window.toast('Палитра применена' if any(value[k] for k in palette.TARGETS) else 'Палитра выключена')
