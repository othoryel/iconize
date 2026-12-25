import os
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch


def widgets(widget, cls):
    if isinstance(widget, cls):
        yield widget
    child = widget.get_first_child()
    while child:
        yield from widgets(child, cls)
        child = child.get_next_sibling()


@unittest.skipUnless(os.environ.get('ICONIZE_TEST_GTK') == '1', 'Run on an isolated GTK display')
class LibraryDialogTest(unittest.TestCase):
    def setUp(self):
        from iconize.gui import Adw, Gtk
        from iconize import core, library, library_dialog
        from PIL import Image

        Adw.init()
        self.Adw, self.Gtk = Adw, Gtk
        self.core, self.library, self.dialog = core, library, library_dialog.LibraryDialog
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        env = patch.dict(os.environ, {
            'APP_ICON_SWITCHER_SEARCH_DIRS': str(root / 'system'),
            'XDG_CONFIG_HOME': str(root / 'config'),
            'XDG_DATA_HOME': str(root / 'data'),
        })
        env.start()
        self.addCleanup(env.stop)
        app_dir = root / 'system'
        app_dir.mkdir()
        self.icon = root / 'icon.png'
        Image.new('RGBA', (16, 16), 'green').save(self.icon)
        for key, name in [('zen', 'Zen'), ('files', 'Файлы'), ('chat', 'Chat')]:
            (app_dir / f'{key}.desktop').write_text(
                f'[Desktop Entry]\nName={name}\nExec={key}\nIcon={self.icon}\n', encoding='utf-8')
        apps = core.list_apps()
        self.window = SimpleNamespace(
            _dock_candidates=apps, _dock_chosen=None, _pins=['files'],
            selected=next(a for a in apps if a.app_id == 'zen'),
            use_tray=Gtk.ToggleButton(), _tray_apps=[], toast=lambda _: None,
            dock_dark=Gtk.ToggleButton(active=True), effect=None,
            refresh=lambda: None, _load_selected=lambda: None, _dock_preview=lambda: None,
            show_source=lambda: None, icon_entry=Gtk.Entry(),
        )

    def test_collection_search_finds_pack_by_app_id(self):
        self.core.set_override('zen', self.icon)
        self.library.save_pack(self.library.pack('Вечер'))
        self.core.reset_override('zen')
        self.core.set_override('chat', self.icon)
        self.library.save_pack(self.library.pack('Утро'))
        dialog = self.dialog(self.window, 'packs')
        search = next(widgets(dialog.get_child(), self.Gtk.SearchEntry), None)
        self.assertIsNotNone(search)
        search.set_text('zen')
        search.emit('search-changed')
        cards = [w for w in widgets(dialog.get_child(), self.Gtk.Box) if w.has_css_class('library-card')]
        visible = [w.get_label() for card in cards if card.get_visible()
                   for w in widgets(card, self.Gtk.Label)]
        self.assertIn('Вечер', visible)
        self.assertNotIn('Утро', visible)

    def test_neighbours_excludes_current_app_and_starts_with_pins(self):
        dialog = self.dialog(self.window, 'preview')
        rows = list(widgets(dialog.get_child(), self.Adw.ActionRow))
        checked = [r.get_title() for r in rows if r.get_activatable_widget().get_active()]
        self.assertEqual(checked, ['Файлы'])
        self.assertNotIn('Zen', [r.get_title() for r in rows])

    def test_batch_keeps_checked_apps_when_search_hides_them(self):
        dialog = self.dialog(self.window, 'batch')
        zen = next(r for r in widgets(dialog.get_child(), self.Adw.ActionRow) if r.get_title() == 'Zen')
        zen.get_activatable_widget().set_active(True)
        search = next(widgets(dialog.get_child(), self.Gtk.SearchEntry))
        search.set_text('chat')
        search.emit('search-changed')
        chat = next(r for r in widgets(dialog.get_child(), self.Adw.ActionRow) if r.get_title() == 'Chat')
        chat.get_activatable_widget().set_active(True)
        apply = next(w for w in widgets(dialog.get_child(), self.Gtk.Button) if w.get_label() == 'Применить')
        with (
            patch('iconize.tray.install') as install,
            patch('iconize.palette.ensure_dock') as ensure,
            patch.object(dialog, 'close'),
        ):
            apply.emit('clicked')
        install.assert_not_called()
        ensure.assert_called_once()
        self.assertEqual(set(self.core.load_config()['overrides']), {'zen', 'chat'})
