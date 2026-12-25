"""Integration with a real Gtk display (run in an isolated Weston)."""
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from PIL import Image


@unittest.skipUnless(os.environ.get('ICONIZE_TEST_GTK') == '1', 'Requires isolated GTK display')
class StudioWindowTest(unittest.TestCase):
    def setUp(self):
        from iconize.gui import MainWindow, Adw
        from iconize import core, tray, palette
        self.core, self.tray, self.palette = core, tray, palette
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        env = patch.dict(os.environ, XDG_CONFIG_HOME=str(root/'config'), XDG_DATA_HOME=str(root/'data'),
                         APP_ICON_SWITCHER_SEARCH_DIRS=str(root/'system'))
        env.start()
        self.addCleanup(env.stop)
        self.icon = root/'music.png'
        Image.new('RGBA',(64,64),'#124455').save(self.icon)
        (root/'system').mkdir()
        (root/'system/fun.dotify.Beta.desktop').write_text(
            '[Desktop Entry]\nName=Dotify Beta\nNoDisplay=true\nStartupWMClass=fun.dotify.Beta\n'
            f'Icon={self.icon}\nExec=beta\n')
        Adw.init()
        self.app = Adw.Application(application_id='io.github.othori.studio.' + self._testMethodName)
        self.app.register(None)
        with patch.object(tray, 'backend', return_value='ryoku'):
            self.w = MainWindow(self.app)
        self.addCleanup(self.w.destroy)

    def test_palette_target_shortcut_and_cancel(self):
        from iconize.palette_dialog import PaletteDialog
        with patch.object(self.palette, 'available', return_value=True):
            dialog = PaletteDialog(self.w)
        dialog.toggle_all.emit('clicked')
        self.assertTrue(all(row.get_active() for row in dialog.switches.values()))
        dialog.toggle_all.emit('clicked')
        self.assertFalse(any(row.get_active() for row in dialog.switches.values()))
        self.assertFalse(self.core.config_path().is_file())

    def test_tray_can_borrow_dock_icon_without_applying(self):
        with patch.object(self.tray, 'subscribe'):
            self.w.use_tray.set_active(True)
        self.w._update_tray(self.w._tray_stop, [dict(id='fun.dotify.Beta', title='Dotify Beta', iconPath='')])
        self.assertTrue(self.w.borrow_btn.get_visible())
        self.w.borrow_btn.emit('clicked')
        self.w._preview()
        self.assertEqual(self.w.icon_entry.get_text(), str(self.icon))
        self.assertTrue(self.w.apply_btn.get_sensitive())
        self.assertFalse(self.core.config_path().exists())
        self.w._stop_tray()

    def test_view_state_survives_palette_refresh(self):
        self.w.catalog_tab.set_active(True)
        self.w.scale.set_value(1.7)
        self.w.refresh_palette()
        self.assertEqual(self.w.inputs.get_visible_child_name(), 'catalog')
        self.assertAlmostEqual(self.w.scale.get_value(), 1.7)
        self.assertTrue(self.w.export_btn.get_sensitive())
        self.w.show_source()
        self.assertEqual(self.w.inputs.get_visible_child_name(), 'local')
