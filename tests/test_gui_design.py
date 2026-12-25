import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class GuiDesignTest(unittest.TestCase):
    def test_zhub_tokens_and_features(self):
        gui = (ROOT / 'iconize/gui.py').read_text(encoding='utf-8')
        for needle in (
                '.brand-mark', '.status-pill', '.custom-badge',
                'border-radius: 14px', 'border-radius: 8px',
                'Только свои', 'Gtk.DropTarget', 'Gdk.KEY_f',
                'on_repair_tray', 'только превью'):
            self.assertIn(needle, gui)
        self.assertNotIn('Ryoku Iris', gui)
        self.assertNotIn('Подключение к Ryoku', gui)

    def test_tray_apply_saves_before_install(self):
        gui = (ROOT / 'iconize/gui.py').read_text(encoding='utf-8')
        worker = gui[gui.index('def _apply_worker'):gui.index('def _apply_done')]
        self.assertLess(worker.index('core.set_tray'), worker.index('tray.install()'))

    def test_tray_status_and_palette_qml_compatibility(self):
        gui = (ROOT / 'iconize/gui.py').read_text(encoding='utf-8')
        palette_qml = (ROOT / 'iconize/effects/Palette.qml').read_text(encoding='utf-8')
        self.assertIn("status = '' if apps else", gui)
        self.assertNotIn('?.', palette_qml)

    def test_library_changes_repair_tray(self):
        dialog = (ROOT / 'iconize/library_dialog.py').read_text(encoding='utf-8')
        changed = dialog[dialog.index('def changed'):dialog.index('def clear')]
        self.assertIn('tray.install()', changed)
