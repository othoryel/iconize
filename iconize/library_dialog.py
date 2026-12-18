"""Collection management and reviewable batch operations."""
from gi.repository import Adw, Gtk, GLib
from . import core, library, tray
from .gui import _column, _label, icon_widget


class LibraryDialog(Adw.Dialog):
    def __init__(self, window, page='packs'):
        super().__init__(title={'packs': 'Наборы', 'history': 'История', 'favorites': 'Избранное', 'batch': 'Несколько приложений', 'preview': 'Состав превью'}[page],
                         content_width=660, content_height=640)
        self.window, self.page = window, page
        view = Adw.ToolbarView()
        self.set_child(view)
        view.add_top_bar(Adw.HeaderBar())
        scroll = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER)
        view.set_content(scroll)
        self.body = _column(12, 20)
        scroll.set_child(self.body)
        self.render()

    def button(self, box, title, action):
        b = Gtk.Button(label=title)
        b.connect('clicked', lambda *_: self.run(action))
        box.append(b)
        return b

    def run(self, action):
        try:
            action()
        except Exception as exc:
            self.window.toast(str(exc))

    def changed(self):
        self.window.refresh()
        self.window._load_selected()
        self.window.toast('Изменения применены')
        self.close()

    def render(self):
        while self.body.get_first_child():
            self.body.remove(self.body.get_first_child())
        getattr(self, self.page)()

    def packs(self):
        row = Gtk.Box(spacing=8)
        self.name = Gtk.Entry(placeholder_text='Название нового набора', hexpand=True)
        row.append(self.name)
        self.button(row, 'Сохранить текущий', self.save)
        self.body.append(row)
        self.body.append(_label('Сохраняются текущие замены дока и трея. Палитра остаётся общей.', ('dim-label',)))
        self.button(self.body, 'Импортировать файл…', self.import_file)
        items = library.read('packs', {})
        if not items:
            self.body.append(_label('Наборов пока нет'))
        for name, data in items.items():
            box = _column(6)
            box.add_css_class('editor-group')
            box.append(_label(f'{name} · {len(data["entries"])} иконок', ('heading',)))
            preview = Gtk.Box(spacing=6)
            for e in data['entries'][:8]:
                preview.append(icon_widget(library.entry_image(e), 44))
            box.append(preview)
            row = Gtk.Box(spacing=6)
            self.button(row, 'Просмотреть и применить', lambda d=data: self.review(d))
            self.button(row, 'Экспорт…', lambda d=data: self.export_file(d))
            self.button(row, 'Удалить', lambda n=name: self.delete_pack(n))
            box.append(row)
            self.body.append(box)

    def save(self):
        name = self.name.get_text().strip()
        if name in library.read('packs', {}):
            raise ValueError('Такое название уже есть. Выберите другое.')
        library.save_pack(library.pack(name))
        self.render()

    def delete_pack(self, name):
        items = library.read('packs', {})
        items.pop(name, None)
        library.write('packs', items)
        self.render()

    def import_file(self):
        chooser = Gtk.FileDialog(title='Импортировать набор Iconize')
        def done(dialog, result):
            try:
                path = dialog.open_finish(result).get_path()
            except GLib.Error:
                return
            self.run(lambda: self.review(library.import_pack(path)))
        chooser.open(self.window, None, done)

    def export_file(self, data):
        chooser = Gtk.FileDialog(title='Экспортировать набор', initial_name=core._sanitize(data['name']) + '.iconize')
        def done(dialog, result):
            try:
                path = dialog.save_finish(result).get_path()
            except GLib.Error:
                return
            self.run(lambda: library.export_pack(data, path))
        chooser.save(self.window, None, done)

    def review(self, data):
        while self.body.get_first_child():
            self.body.remove(self.body.get_first_child())
        self.body.append(_label(data['name'], ('title-2',)))
        note = _label('Выберите соответствия. Остальные иконки останутся прежними. Изменение можно отменить в истории.')
        note.set_wrap(True)
        self.body.append(note)
        apps = core.list_apps()
        tray_apps = self.window._tray_apps
        choices = []
        for e in data['entries']:
            candidates = apps if e['kind'] == 'dock' else tray_apps
            row = Gtk.Box(spacing=10)
            row.append(icon_widget(library.entry_image(e), 44))
            label = _label(e['name'] + (' · Трей' if e['kind'] == 'tray' else ' · Док'), ellipsize=True, max_chars=22)
            label.set_hexpand(True)
            row.append(label)
            combo = Gtk.DropDown.new_from_strings(['Пропустить'] + [a.name + ' · ' + a.app_id for a in candidates])
            exact = [i for i, a in enumerate(candidates) if a.app_id == e['app_id']]
            combo.set_selected(exact[0] + 1 if exact else 0)
            row.append(combo)
            choices.append((combo, candidates))
            self.body.append(row)
        def apply():
            mapping = {i: candidates[c.get_selected() - 1].app_id for i, (c, candidates) in enumerate(choices) if c.get_selected() > 0}
            if not mapping:
                raise ValueError('Не выбрано ни одного приложения')
            keys = [(data['entries'][i]['kind'], key) for i, key in mapping.items()]
            if len(set(keys)) != len(keys):
                raise ValueError('Одно приложение назначено нескольким иконкам')
            if any(kind == 'tray' for kind, _ in keys):
                tray.install()
            library.apply_pack(data, mapping)
            self.changed()
        self.button(self.body, 'Применить выбранные', apply)
        self.button(self.body, 'Назад к наборам', self.render)

    def history(self):
        self.button(self.body, 'Отменить последнее изменение', lambda: (library.undo(), self.changed()))
        selected = self.window.selected
        if selected:
            self.body.append(_label('Версии: ' + selected.name, ('heading',)))
        items = library.read('history', [])
        if not items:
            self.body.append(_label('История пуста'))
        for item in reversed(items):
            row = Gtk.Box(spacing=8)
            state = item['state']
            scope = state.get('trayIcons', {}) if self.window.use_tray.get_active() else state
            value = scope.get('overrides', {}).get(selected.app_id, '') if selected else ''
            if selected:
                row.append(icon_widget(value or getattr(selected, 'original_icon', selected.icon), 40))
            label = _label(item['time'].replace('T', ' '))
            label.set_hexpand(True)
            row.append(label)
            if selected:
                self.button(row, 'Вернуть иконку', lambda s=scope, t=state: self.restore_one(s, t))
            self.button(row, 'Вернуть всё', lambda s=state: (library.restore(s), self.changed()))
            self.body.append(row)

    def restore_one(self, source, old):
        key = self.window.selected.app_id
        target = library.state(core.load_config())
        scope = target.setdefault('trayIcons', {}) if self.window.use_tray.get_active() else target
        for section in library.SECTIONS:
            scope.setdefault(section, {}).pop(key, None)
            if key in source.get(section, {}):
                scope[section][key] = source[section][key]
        if self.window.use_tray.get_active():
            target['tray'].pop(key, None)
            if key in old['tray']:
                target['tray'][key] = old['tray'][key]
        library.restore(target)
        self.changed()

    def favorites(self):
        items = library.read('favorites', [])
        if not items:
            self.body.append(_label('Сохраните выбранную иконку кнопкой «В избранное» в редакторе.'))
        for item in items:
            row = Gtk.Box(spacing=8)
            row.append(icon_widget(item['path'], 48))
            title = _label(item['title'], ellipsize=True, max_chars=25)
            title.set_tooltip_text('\n'.join([item['author'], item['source']]))
            title.set_hexpand(True)
            row.append(title)
            self.button(row, 'Выбрать', lambda p=item['path']: (self.window.icon_entry.set_text(p), self.close()))
            self.button(row, 'Удалить', lambda p=item['path']: self.remove_favorite(p))
            self.body.append(row)

    def remove_favorite(self, path):
        library.write('favorites', [i for i in library.read('favorites', []) if i['path'] != path])
        self.render()

    def batch(self):
        in_tray = self.window.use_tray.get_active()
        apps = self.window._tray_apps if in_tray else core.list_apps()
        self.body.append(_label('Трей' if in_tray else 'Док', ('heading',)))
        self.batch_apps = []
        search = Gtk.SearchEntry(placeholder_text='Поиск приложений…')
        self.body.append(search)
        all_button = Gtk.CheckButton(label='Выбрать все видимые')
        self.body.append(all_button)
        scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, core.MIN_SCALE, core.MAX_SCALE, .05)
        scale.set_value(1)
        scale.set_digits(2)
        scale.set_draw_value(True)
        self.body.append(_label('Масштаб: 1.00 = 100 %'))
        self.body.append(scale)
        normalize = Gtk.CheckButton(label='Убрать прозрачные поля')
        self.body.append(normalize)
        row = Gtk.Box(spacing=8)
        def selected():
            result = [a for a, check in self.batch_apps if check.get_active() and check.get_visible()]
            if not result:
                raise ValueError('Выберите приложения')
            return result
        def apply(reset=False):
            values = selected()
            if in_tray and not reset:
                tray.install()
            library.batch(values, scale=scale.get_value(), normalize=normalize.get_active(), reset=reset, in_tray=in_tray)
            self.changed()
        self.button(row, 'Применить', apply)
        self.button(row, 'Вернуть исходные', lambda: apply(True))
        self.body.append(row)
        name = Gtk.Entry(placeholder_text='Название набора из выбранных')
        self.body.append(name)
        def save():
            keys = {('tray' if in_tray else 'dock', a.app_id) for a in selected()}
            if name.get_text().strip() in library.read('packs', {}):
                raise ValueError('Такое название уже есть')
            data = library.pack(name.get_text(), keys)
            if not data['entries']:
                raise ValueError('У выбранных приложений нет замен для сохранения')
            library.save_pack(data)
            self.window.toast('Набор сохранён')
        self.button(self.body, 'Сохранить выбранные в набор', save)
        for app in apps:
            check = Gtk.CheckButton(label=app.name + ' · ' + app.app_id)
            self.batch_apps.append((app, check))
            self.body.append(check)
        search.connect('search-changed', lambda e: [c.set_visible(e.get_text().lower() in (a.name + a.app_id).lower()) for a, c in self.batch_apps])
        all_button.connect('toggled', lambda b: [c.set_active(b.get_active()) for _, c in self.batch_apps if c.get_visible()])

    def preview(self):
        self.body.append(_label('Выберите до шести соседних иконок. Текущая иконка добавляется автоматически.'))
        apps = self.window._dock_candidates
        chosen = getattr(self.window, '_dock_chosen', None)
        checks = []
        for i, app in enumerate(apps):
            check = Gtk.CheckButton(label=app.name, active=(app.app_id in chosen if chosen is not None else i < 4))
            checks.append((app.app_id, check))
            self.body.append(check)
        def apply():
            selected = {key for key, check in checks if check.get_active()}
            if len(selected) > 6:
                raise ValueError('Выберите не более шести иконок')
            self.window._dock_chosen = selected
            self.window._dock_preview()
            self.close()
        self.button(self.body, 'Показать', apply)
