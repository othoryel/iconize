"""Collection management and reviewable batch operations."""
from .gui import _column, _label, icon_widget
from gi.repository import Adw, GLib, Gtk
from . import core, library, palette, studio, tray

PAGES = (
    ('packs', 'Наборы'),
    ('favorites', 'Избранное'),
    ('history', 'История'),
    ('batch', 'Массово'),
    ('preview', 'Соседи'),
)


def _rows():
    rows = Gtk.ListBox(selection_mode=Gtk.SelectionMode.NONE)
    rows.add_css_class('boxed-list')
    return rows


def _row(title, subtitle='', icon=None):
    row = Adw.ActionRow(title=GLib.markup_escape_text(title), subtitle=GLib.markup_escape_text(subtitle))
    row.set_title_lines(1)
    row.set_subtitle_lines(1)
    if icon is not None:
        row.add_prefix(icon)
    return row


class LibraryDialog(Adw.Dialog):
    def __init__(self, window, page='packs'):
        super().__init__(title='Библиотека', content_width=720, content_height=640)
        self.window, self.page = window, page
        self.queries = {}
        self.view = Adw.ToolbarView()
        self.overlay = Adw.ToastOverlay(child=self.view)
        self.set_child(self.overlay)

        self.header = Adw.HeaderBar(title_widget=Adw.WindowTitle(title='Библиотека'))
        self.back = Gtk.Button(icon_name='go-previous-symbolic', tooltip_text='К наборам')
        self.back.connect('clicked', lambda *_: self.render())
        self.header.pack_start(self.back)
        self.view.add_top_bar(self.header)

        self.nav = Gtk.FlowBox(homogeneous=True, min_children_per_line=1, max_children_per_line=5,
                               selection_mode=Gtk.SelectionMode.NONE, column_spacing=2, row_spacing=2,
                               margin_start=12, margin_end=12, margin_bottom=6)
        self.nav.add_css_class('library-nav')
        first = None
        for key, title in PAGES:
            toggle = Gtk.ToggleButton(label=title, active=key == page, hexpand=True)
            toggle.add_css_class('flat')
            if first is None:
                first = toggle
            else:
                toggle.set_group(first)
            toggle.connect('toggled', self.switch_page, key)
            self.nav.append(toggle)
            toggle.get_parent().set_focusable(False)
        self.view.add_top_bar(self.nav)
        narrow = Adw.Breakpoint.new(Adw.BreakpointCondition.parse('max-width: 500sp'))
        narrow.add_setter(self.nav, 'max-children-per-line', 3)
        self.add_breakpoint(narrow)

        self.scroll = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER, vexpand=True)
        self.view.set_content(self.scroll)
        clamp = Adw.Clamp(maximum_size=640, tightening_threshold=520)
        self.scroll.set_child(clamp)
        self.body = _column(14, 14)
        clamp.set_child(self.body)

        self.actions = Gtk.ActionBar()
        self.view.add_bottom_bar(self.actions)
        self.render()

    def switch_page(self, button, page):
        if button.get_active() and page != self.page:
            self.page = page
            self.run(self.render)

    def button(self, box, title, action, icon=None, css=('flat',)):
        button = Gtk.Button(label=title) if icon is None else Gtk.Button(icon_name=icon, tooltip_text=title)
        if icon:
            button.update_property([Gtk.AccessibleProperty.LABEL], [title])
        for name in css:
            button.add_css_class(name)
        button.connect('clicked', lambda *_: self.run(action))
        box.append(button)
        return button

    def notify(self, message):
        self.overlay.add_toast(Adw.Toast(title=message, use_markup=False))

    def run(self, action):
        try:
            action()
        except Exception as exc:
            self.notify(str(exc))

    def confirm(self, title, description, action_label, action, *, destructive=True):
        dialog = Adw.AlertDialog(heading=title, body=description)
        dialog.add_response('cancel', 'Отмена')
        dialog.add_response('accept', action_label)
        dialog.set_default_response('cancel')
        dialog.set_close_response('cancel')
        if destructive:
            dialog.set_response_appearance('accept', Adw.ResponseAppearance.DESTRUCTIVE)
        dialog.connect('response::accept', lambda *_: self.run(action))
        dialog.present(self)

    def changed(self, before):
        after = library.state(core.load_config())
        warnings = []
        if any(before[k] != after[k] for k in ('tray', 'trayIcons')):
            try:
                tray.install()
            except Exception as exc:
                warnings.append(str(exc))
        if any(before[k] != after[k] for k in library.SECTIONS):
            try:
                palette.ensure_dock()
            except Exception as exc:
                warnings.append(str(exc))
        self.window.refresh()
        self.window._load_selected()
        if hasattr(self.window, '_update_tray_status'):
            self.window._update_tray_status()
        message = 'Изменения применены'
        if warnings:
            message = 'Изменения сохранены. ' + ' '.join(warnings)
        self.window.toast(message)
        self.close()

    def change(self, action):
        before = library.state(core.load_config())
        action()
        self.changed(before)

    def clear(self):
        while self.body.get_first_child():
            self.body.remove(self.body.get_first_child())
        self.actions.set_center_widget(None)
        self.actions.set_revealed(False)
        self.scroll.get_vadjustment().set_value(0)

    def render(self):
        self.clear()
        self.header.get_title_widget().set_title('Библиотека')
        self.back.set_visible(False)
        self.nav.set_visible(True)
        getattr(self, self.page)()

    def empty(self, icon, title, description=''):
        page = Adw.StatusPage(icon_name=icon, title=title, description=description)
        page.add_css_class('compact')
        self.body.append(page)
        return page

    def footer(self):
        row = Gtk.Box(spacing=6)
        self.actions.set_center_widget(row)
        self.actions.set_revealed(True)
        return row

    def search(self, collection, entries, placeholder):
        search = Gtk.SearchEntry(placeholder_text=placeholder, hexpand=True)
        page = self.page
        search.set_text(self.queries.get(page, ''))
        results = Gtk.Box(spacing=8)
        results.append(search)
        count = _label('', ('dim-label', 'caption'))
        results.append(count)
        self.body.append(results)
        self.body.append(collection)
        empty = self.empty('system-search-symbolic', 'Ничего не найдено')
        searchable = [(widget, text.casefold()) for widget, text in entries]

        def filter_rows(entry):
            self.queries[page] = entry.get_text()
            words = entry.get_text().casefold().split()
            shown = 0
            for widget, text in searchable:
                matches = all(word in text for word in words)
                widget.set_visible(matches)
                shown += matches
            count.set_text(f'{shown} из {len(searchable)}' if words else f'Всего: {shown}')
            empty.set_visible(shown == 0)

        search.connect('search-changed', filter_rows)
        filter_rows(search)
        return search

    def _pack_form(self, title, action):
        group = Adw.PreferencesGroup()
        entry = Adw.EntryRow(title=title)
        controls = Gtk.Box(valign=Gtk.Align.CENTER)
        save = self.button(controls, 'Сохранить', lambda: action(entry.get_text().strip()))
        save.set_sensitive(False)
        entry.connect('changed', lambda *_: save.set_sensitive(bool(entry.get_text().strip())))
        entry.add_suffix(controls)
        entry.connect('entry-activated', lambda *_: self.run(lambda: action(entry.get_text().strip())))
        group.add(entry)
        self.body.append(group)
        return entry

    def save(self, name, keys=None):
        if name in library.read('packs', {}):
            raise ValueError('Такое название уже есть')
        data = library.pack(name, keys)
        if not data['entries']:
            raise ValueError('Для набора нужна хотя бы одна заменённая иконка')
        library.save_pack(data)

    # -- packs --------------------------------------------------------------

    def packs(self):
        self._pack_form('Название нового набора', lambda name: (self.save(name), self.render()))
        items = library.read('packs', {})
        heading = Gtk.Box(spacing=8)
        label = _label('Коллекция', ('section-title',))
        label.set_hexpand(True)
        heading.append(label)
        self.button(heading, 'Импортировать…', self.import_file)
        self.body.append(heading)
        if not items:
            self.empty('folder-pictures-symbolic', 'Наборов пока нет',
                       'Текущие замены можно сохранить в набор или импортировать из файла .iconize')
            return
        cards = _column(8)
        searchable = []
        for name, data in reversed(items.items()):
            card = self.pack_card(name, data)
            cards.append(card)
            info = ' '.join(f"{e['name']} {e['app_id']}" for e in data['entries'])
            searchable.append((card, f'{name} {info}'))
        self.search(cards, searchable, 'Поиск по набору или приложению')

    def pack_card(self, name, data):
        box = _column(8)
        box.add_css_class('editor-group')
        box.add_css_class('library-card')
        heading = Gtk.Box(spacing=8)
        titles = _column(2)
        titles.set_hexpand(True)
        label = _label(name, ('heading',), ellipsize=True, max_chars=35)
        label.set_tooltip_text(name)
        titles.append(label)
        titles.append(_label(f"Иконок: {len(data['entries'])}", ('dim-label', 'caption')))
        heading.append(titles)

        menu = Gtk.MenuButton(icon_name='view-more-symbolic', tooltip_text='Действия с набором',
                              valign=Gtk.Align.CENTER)
        menu.add_css_class('flat')
        popover = Gtk.Popover()
        actions = _column(2, 4)
        self.button(actions, 'Экспортировать…', lambda: (popover.popdown(), self.export_file(data)))
        self.button(actions, 'Удалить набор…', lambda: (popover.popdown(), self.delete_pack(name)),
                    css=('flat', 'destructive-action'))
        popover.set_child(actions)
        menu.set_popover(popover)
        heading.append(menu)
        box.append(heading)

        row = Gtk.Box(spacing=8)
        art = Gtk.Box(spacing=6, hexpand=True)
        art.add_css_class('pack-art')
        entries = data['entries']
        for entry in entries[:4]:
            image = icon_widget(library.entry_image(entry), 32)
            image.set_tooltip_text(entry['name'])
            art.append(image)
        if len(entries) > 4:
            art.append(_label(f'+{len(entries) - 4}', ('dim-label', 'caption')))
        row.append(art)
        self.button(row, 'Открыть', lambda: self.review(data), css=('pill',)).set_valign(Gtk.Align.CENTER)
        box.append(row)
        return box

    def delete_pack(self, name):
        def remove():
            items = library.read('packs', {})
            items.pop(name, None)
            library.write('packs', items)
            self.render()
        self.confirm('Удалить набор?', name, 'Удалить', remove)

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
        self.clear()
        self.nav.set_visible(False)
        self.back.set_visible(True)
        self.header.get_title_widget().set_title(data['name'])
        rows = _rows()
        tray_apps = [app for app in self.window._tray_apps if self.can_edit_tray(app)]
        candidates_by_kind = {'dock': core.list_apps(), 'tray': tray_apps}
        choices = []
        for entry in data['entries']:
            candidates = candidates_by_kind[entry['kind']]
            scope = 'Трей' if entry['kind'] == 'tray' else 'Док'
            row = _row(entry['name'], scope, icon_widget(library.entry_image(entry), 32))
            combo = Gtk.DropDown.new_from_strings(
                ['Пропустить'] + [f'{a.name} · {a.app_id}' for a in candidates])
            combo.set_enable_search(True)
            combo.set_valign(Gtk.Align.CENTER)
            factory = Gtk.SignalListItemFactory()
            factory.connect('setup', lambda _, item: item.set_child(
                _label('', ellipsize=True, max_chars=15)))
            def bind(_, item):
                text = item.get_item().get_string()
                item.get_child().set_text(text.split(' · ', 1)[0])
                item.get_child().set_tooltip_text(text)
            factory.connect('bind', bind)
            combo.set_factory(factory)
            list_factory = Gtk.SignalListItemFactory()
            list_factory.connect('setup', lambda _, item: item.set_child(
                _label('', ellipsize=True, max_chars=32)))
            list_factory.connect('bind', lambda _, item: item.get_child().set_text(item.get_item().get_string()))
            combo.set_list_factory(list_factory)
            combo.set_selected(next((i for i, app in enumerate(candidates, 1)
                                     if app.app_id.casefold() == entry['app_id'].casefold()), 0))
            row.add_suffix(combo)
            choices.append((combo, candidates))
            rows.append(row)
        if choices:
            self.body.append(rows)
        else:
            self.empty('folder-pictures-symbolic', 'В наборе нет иконок')

        def mapping():
            return {i: candidates[combo.get_selected() - 1].app_id
                    for i, (combo, candidates) in enumerate(choices)
                    if 0 < combo.get_selected() <= len(candidates)}

        def apply():
            selected = mapping()
            keys = {(data['entries'][i]['kind'], key) for i, key in selected.items()}
            if len(keys) != len(selected):
                raise ValueError('Одно приложение назначено нескольким иконкам')
            self.change(lambda: library.apply_pack(data, selected))

        button = self.button(self.footer(), '', apply, css=('suggested-action',))

        def update(*_):
            count = len(mapping())
            button.set_label(f'Применить ({count})')
            button.set_sensitive(count > 0)

        for combo, _ in choices:
            combo.connect('notify::selected', update)
        update()

    # -- history ------------------------------------------------------------

    def history(self):
        items = library.read('history', [])
        if not items:
            self.empty('document-open-recent-symbolic', 'История пуста')
            return
        app = self.window.selected
        in_tray = self.window.use_tray.get_active()
        current_scope = library.state(core.load_config())
        last = library.read('history-current', {})
        if last.get('key') == current_scope:
            current_scope = last['state']
        if in_tray:
            current_scope = current_scope.get('trayIcons', {})
        heading = Gtk.Box(spacing=8)
        title = _label(app.name if app else 'Все изменения', ('section-title',), ellipsize=True)
        title.set_hexpand(True)
        heading.append(title)
        heading.append(_label(f'Снимков: {len(items)}', ('dim-label', 'caption')))
        self.body.append(heading)
        rows = _rows()
        for item in reversed(items):
            state = item['state']
            scope = state.get('trayIcons', {}) if in_tray else state
            icon = None
            subtitle = ''
            if app:
                value = core.config_value(scope.get('overrides'), app.app_id)
                icon = icon_widget(value or getattr(app, 'original_icon', app.icon), 40)
                scale = core.config_value(scope.get('scales'), app.app_id, 1)
                subtitle = f'{scale * 100:.0f} %' if value else 'Исходная иконка'
            row = _row(item['time'].replace('T', ' '), subtitle, icon)
            actions = Gtk.Box(spacing=2, valign=Gtk.Align.CENTER)
            if app:
                restore = self.button(actions, 'Вернуть эту иконку', lambda s=scope, t=state: self.restore_one(s, t),
                                      icon='edit-undo-symbolic')
                restore.set_sensitive(any(core.config_value(scope.get(section), app.app_id) !=
                                          core.config_value(current_scope.get(section), app.app_id)
                                          for section in library.SECTIONS))
            self.button(actions, 'Восстановить весь снимок…', lambda s=state: self.confirm(
                'Восстановить снимок?', 'Версии иконок в доке и трее будут восстановлены из этого снимка.',
                'Восстановить', lambda: self.change(lambda: library.restore(s)), destructive=False),
                icon='document-revert-symbolic')
            row.add_suffix(actions)
            rows.append(row)
        self.body.append(rows)
        self.button(self.footer(), 'Отменить последнее изменение', lambda: self.change(library.undo))

    def restore_one(self, source, old):
        key = self.window.selected.app_id
        target = library.state(core.load_config())
        in_tray = self.window.use_tray.get_active()
        scope = target.setdefault('trayIcons', {}) if in_tray else target
        for section in library.SECTIONS:
            scope.setdefault(section, {}).pop(key, None)
            if key in source.get(section, {}):
                scope[section][key] = source[section][key]
        if in_tray:
            target['tray'].pop(key, None)
            if key in old['tray']:
                target['tray'][key] = old['tray'][key]
        self.change(lambda: library.restore(target))

    # -- favorites ----------------------------------------------------------

    def favorites(self):
        items = library.read('favorites', [])
        if not items:
            self.empty('starred-symbolic', 'Избранное пусто',
                       'Звёздочка в редакторе сохраняет иконку сюда')
            return
        grid = Gtk.FlowBox(homogeneous=True, min_children_per_line=2, max_children_per_line=5,
                           selection_mode=Gtk.SelectionMode.NONE, column_spacing=6, row_spacing=6)
        searchable = []
        for item in reversed(items):
            card = _column(2)
            button = self.button(card, '', lambda p=item['path']: self.pick_favorite(p), css=('icon-card',))
            text = item['title'] or 'Иконка'
            button.set_tooltip_text(text)
            button.update_property([Gtk.AccessibleProperty.LABEL], [text])
            content = _column(6, 4)
            content.append(icon_widget(item['path'], 48))
            content.append(_label(text, ('heading',), xalign=.5, ellipsize=True, max_chars=12))
            content.append(_label(item['author'] or item['source'], ('dim-label', 'caption'),
                                  xalign=.5, ellipsize=True, max_chars=12))
            button.set_child(content)
            button.set_sensitive(self.window.selected is not None)
            remove = self.button(card, 'Убрать из избранного…', lambda i=item: self.confirm(
                'Убрать из избранного?', i['title'], 'Убрать', lambda: self.remove_favorite(i['path'])),
                icon='user-trash-symbolic')
            remove.set_halign(Gtk.Align.CENTER)
            grid.append(card)
            child = card.get_parent()
            child.set_focusable(False)
            searchable.append((child, f"{item['title']} {item['author']} {item['source']}"))
        self.search(grid, searchable, 'Поиск в избранном')

    def pick_favorite(self, path):
        self.window.show_source()
        self.window.icon_entry.set_text(path)
        self.close()

    def remove_favorite(self, path):
        library.write('favorites', [i for i in library.read('favorites', []) if i['path'] != path])
        self.render()

    # -- batch --------------------------------------------------------------

    def can_edit_tray(self, app):
        return getattr(self.window, '_tray_backend', '') != 'sni' or app.capability == 'theme'

    def app_checklist(self, apps, chosen, on_check):
        rows = _rows()
        checks = []
        searchable = []
        for app in apps:
            check = Gtk.CheckButton(active=app.app_id in chosen, valign=Gtk.Align.CENTER)
            row = _row(app.name, app.app_id, icon_widget(app.icon, 32))
            row.add_prefix(check)
            row.set_activatable_widget(check)
            check.connect('toggled', on_check)
            rows.append(row)
            checks.append((app, check, row))
            searchable.append((row, f'{app.name} {app.app_id}'))
        self.search(rows, searchable, 'Имя или ID приложения')
        return checks

    def batch(self):
        in_tray = self.window.use_tray.get_active()
        apps = self.window._tray_apps if in_tray else core.list_apps()
        if in_tray:
            apps = [app for app in apps if self.can_edit_tray(app)]
        if not apps:
            self.empty('edit-select-all-symbolic', 'Нет доступных приложений')
            return
        options = Adw.PreferencesGroup(title='Трей' if in_tray else 'Док')
        scale_row = Adw.ActionRow(title='Размер')
        scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, core.MIN_SCALE, core.MAX_SCALE, .05)
        scale.set_value(1)
        scale.set_size_request(108, -1)
        scale.set_valign(Gtk.Align.CENTER)
        scale.set_draw_value(False)
        value = _label('100 %', ('scale-value',), xalign=1)
        value.set_width_chars(5)
        scale.connect('value-changed', lambda s: value.set_text(f'{s.get_value() * 100:.0f} %'))
        scale_row.add_suffix(scale)
        scale_row.add_suffix(value)
        options.add(scale_row)
        normalize = Adw.SwitchRow(title='Убрать прозрачные поля')
        options.add(normalize)
        self.body.append(options)

        heading = Gtk.Box(spacing=8)
        selection = _label('', ('section-title',))
        selection.set_hexpand(True)
        heading.append(selection)
        self.button(heading, 'Отметить видимые', lambda: select_visible(True), icon='edit-select-all-symbolic')
        self.button(heading, 'Снять все отметки', lambda: select_visible(False), icon='edit-clear-all-symbolic')
        self.body.append(heading)

        def selected():
            return [app for app, check, _ in checks if check.get_active()]

        def select_visible(active):
            for _, check, row in checks:
                if not active or row.get_visible():
                    check.set_active(active)

        def update(*_):
            count = len(selected())
            selection.set_text(f'Выбрано: {count}')
            for button in (apply_button, reset, save_button):
                button.set_sensitive(count > 0)

        checks = self.app_checklist(apps, (), update)

        def apply(reset=False):
            self.change(lambda: library.batch(selected(), scale=scale.get_value(),
                                              normalize=normalize.get_active(), reset=reset, in_tray=in_tray))

        def save():
            def create():
                keys = {('tray' if in_tray else 'dock', app.app_id) for app in selected()}
                self.save(entry.get_text().strip(), keys)
                self.notify('Набор сохранён')
            entry = Gtk.Entry(placeholder_text='Название набора')
            dialog = Adw.AlertDialog(heading='Сохранить выбранные', extra_child=entry)
            dialog.add_response('cancel', 'Отмена')
            dialog.add_response('accept', 'Сохранить')
            dialog.set_response_appearance('accept', Adw.ResponseAppearance.SUGGESTED)
            dialog.set_response_enabled('accept', False)
            entry.connect('changed', lambda *_: dialog.set_response_enabled('accept', bool(entry.get_text().strip())))
            dialog.set_default_response('accept')
            dialog.set_close_response('cancel')
            dialog.connect('response::accept', lambda *_: self.run(create))
            dialog.present(self)

        bar = self.footer()
        save_button = self.button(bar, 'Сохранить в набор…', save, icon='document-save-symbolic')
        reset = self.button(bar, 'Сбросить…', lambda: self.confirm(
            'Сбросить выбранные иконки?', f'Приложений: {len(selected())}', 'Сбросить', lambda: apply(True)))
        apply_button = self.button(bar, 'Применить', apply, css=('suggested-action',))
        update()

    # -- preview neighbours -------------------------------------------------

    def preview(self):
        active = self.window.selected
        if not active:
            self.empty('view-grid-symbolic', 'Приложение не выбрано')
            return
        apps = self.window._dock_candidates
        chosen = self.window._dock_chosen
        pins = () if self.window.use_tray.get_active() else self.window._pins
        defaults = studio.neighbours(apps, active, pins=pins)
        available = [app for app in apps if app.app_id != active.app_id]
        checked = {app.app_id for app in defaults} if chosen is None else chosen

        row = Gtk.Box(spacing=6, halign=Gtk.Align.CENTER)
        row.add_css_class('dock-preview')
        row.add_css_class('dock-dark' if self.window.dock_dark.get_active() else 'dock-light')
        self.body.append(row)
        count = _label('', ('dim-label', 'caption'), xalign=.5)
        self.body.append(count)

        def update(*_):
            selected = {app.app_id for app, check, _ in checks if check.get_active()}
            while row.get_first_child():
                row.remove(row.get_first_child())
            for app in studio.neighbours(apps, active, chosen=selected):
                image = icon_widget(app.icon, 28, self.window.effect)
                image.set_tooltip_text(app.name)
                if app.app_id == active.app_id:
                    image.add_css_class('active-sample')
                row.append(image)
            count.set_text(f'Соседи: {len(selected)} из 6')
            for _, check, _ in checks:
                check.set_sensitive(check.get_active() or len(selected) < 6)
            apply_button.set_sensitive(len(selected) <= 6)

        checks = self.app_checklist(available, checked, update)

        def apply(automatic=False):
            self.window._dock_chosen = None if automatic else {
                app.app_id for app, check, _ in checks if check.get_active()}
            self.window._dock_preview()
            self.close()

        footer = self.footer()
        self.button(footer, 'Автоматически', lambda: apply(True))
        apply_button = self.button(footer, 'Показать', apply, css=('suggested-action',))
        update()
