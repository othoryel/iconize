'''GTK4/Adwaita interface for Iconize.'''
from __future__ import annotations
import gi
gi.require_version('Gtk', '4.0')
gi.require_version('Adw', '1')
from gi.repository import Adw, Gio, Gtk
from . import core

def icon_widget(value, size=48):
    if value and '/' in value:
        img = Gtk.Image.new_from_file(value)
    else:
        img = Gtk.Image.new_from_icon_name(value or 'application-x-executable')
    img.set_pixel_size(size)
    return img

class MainWindow(Adw.ApplicationWindow):
    def __init__(self, app):
        super().__init__(application=app)
        self.set_title('Iconize')
        self.set_default_size(760, 640)
        self.selected = None
        self.query = ''
        self.toast_overlay = Adw.ToastOverlay()
        self.set_content(self.toast_overlay)
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        self.toast_overlay.set_child(box)
        header = Adw.HeaderBar()
        box.append(header)
        import_btn = Gtk.Button(label='Импорт из Shima')
        import_btn.connect('clicked', self.on_import)
        header.pack_end(import_btn)
        reset_all_btn = Gtk.Button(label='Сбросить все')
        reset_all_btn.connect('clicked', self.on_reset_all)
        header.pack_end(reset_all_btn)
        self.search = Gtk.SearchEntry(placeholder_text='Поиск приложений…')
        self.search.connect('search-changed', self.on_search)
        box.append(self.search)
        scrolled = Gtk.ScrolledWindow(vexpand=True)
        box.append(scrolled)
        self.listbox = Gtk.ListBox(selection_mode=Gtk.SelectionMode.SINGLE)
        self.listbox.connect('row-selected', self.on_row_selected)
        scrolled.set_child(self.listbox)
        self.editor = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8, margin_top=12, margin_bottom=12, margin_start=12, margin_end=12)
        self.editor.set_visible(False)
        box.append(self.editor)
        self.name_label = Gtk.Label(xalign=0)
        self.editor.append(self.name_label)
        self.id_label = Gtk.Label(xalign=0)
        self.editor.append(self.id_label)
        self.icon_entry = Gtk.Entry(placeholder_text='Имя из темы или /путь/к/иконке')
        self.editor.append(self.icon_entry)
        scale_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        scale_row.append(Gtk.Label(label='Размер'))
        self.scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, 0.5, 2.0, 0.05)
        self.scale.set_value(1.0)
        self.scale.set_hexpand(True)
        self.scale.set_draw_value(True)
        scale_row.append(self.scale)
        self.editor.append(scale_row)
        btn_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        apply_btn = Gtk.Button(label='Применить')
        apply_btn.add_css_class('suggested-action')
        apply_btn.connect('clicked', self.on_apply)
        btn_row.append(apply_btn)
        choose_btn = Gtk.Button(label='Выбрать файл…')
        choose_btn.connect('clicked', self.on_choose)
        btn_row.append(choose_btn)
        reset_btn = Gtk.Button(label='Сбросить')
        reset_btn.connect('clicked', self.on_reset)
        btn_row.append(reset_btn)
        self.editor.append(btn_row)
        self.refresh()
    def toast(self, message):
        self.toast_overlay.add_toast(Adw.Toast.new(message))
    def refresh(self):
        config = core.load_config()
        apps = core.list_apps()
        q = self.query.strip().lower()
        if q:
            apps = [a for a in apps if q in a.name.lower() or q in a.app_id.lower()]
        while True:
            row = self.listbox.get_row_at_index(0)
            if row is None:
                break
            self.listbox.remove(row)
        for app in apps[:200]:
            row = Gtk.ListBoxRow()
            row.app = app
            hbox = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=12, margin_top=6, margin_bottom=6, margin_start=12, margin_end=12)
            custom = config['overrides'].get(app.app_id, '')
            hbox.append(icon_widget(custom or app.icon, 36))
            vbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2)
            vbox.set_hexpand(True)
            vbox.append(Gtk.Label(label=app.name, xalign=0))
            sub = 'Своя: ' + custom if custom else app.app_id
            vbox.append(Gtk.Label(label=sub, xalign=0))
            hbox.append(vbox)
            row.set_child(hbox)
            self.listbox.append(row)
    def on_search(self, entry):
        self.query = entry.get_text()
        self.refresh()
    def on_row_selected(self, listbox, row):
        if row is None:
            return
        app = row.app
        self.selected = app
        config = core.load_config()
        self.name_label.set_text(app.name)
        self.id_label.set_text(app.app_id)
        self.icon_entry.set_text(config['overrides'].get(app.app_id, ''))
        self.scale.set_value(float(config['scales'].get(app.app_id, 1.0) or 1.0))
        self.editor.set_visible(True)
    def on_apply(self, _btn):
        if not self.selected:
            return
        try:
            prepared = core.set_override(self.selected.app_id, self.icon_entry.get_text(), self.scale.get_value())
        except Exception as exc:
            self.toast('Ошибка: ' + str(exc))
            return
        self.toast('Готово: ' + prepared)
        self.refresh()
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
    def on_reset(self, _btn):
        if not self.selected:
            return
        core.reset_override(self.selected.app_id)
        self.icon_entry.set_text('')
        self.scale.set_value(1.0)
        self.toast('Иконка сброшена')
        self.refresh()
    def on_reset_all(self, _btn):
        core.reset_all()
        self.toast('Все иконки сброшены')
        self.refresh()
    def on_import(self, _btn):
        try:
            count = core.import_shima()
        except Exception as exc:
            self.toast('Ошибка импорта: ' + str(exc))
            return
        self.toast('Импортировано: ' + str(count))
        self.refresh()

class App(Adw.Application):
    def __init__(self):
        super().__init__(application_id='io.github.othori.iconize', flags=Gio.ApplicationFlags.FLAGS_NONE)
        self.window = None
    def do_activate(self):
        if not self.window:
            self.window = MainWindow(self)
        self.window.present()

def run_gui():
    app = App()
    return app.run(None)
