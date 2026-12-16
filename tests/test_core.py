import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from PIL import Image
from iconize import core

class CoreTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.sys_dir = self.root / 'apps'
        self.sys_dir.mkdir()
        self.old = {}
        for key in ('APP_ICON_SWITCHER_SEARCH_DIRS', 'XDG_CONFIG_HOME', 'XDG_DATA_HOME'):
            self.old[key] = os.environ.get(key)
        os.environ['APP_ICON_SWITCHER_SEARCH_DIRS'] = str(self.sys_dir)
        os.environ['XDG_CONFIG_HOME'] = str(self.root / 'config')
        os.environ['XDG_DATA_HOME'] = str(self.root / 'data')
        (self.sys_dir / 'zen.desktop').write_text('[Desktop Entry]\nName=Zen Browser\nExec=zen\nIcon=zen\nType=Application\n', encoding='utf-8')
        img = Image.new('RGBA', (64, 64), (255, 0, 0, 255))
        self.icon = self.root / 'icon.png'
        img.save(self.icon)
    def tearDown(self):
        for key, value in self.old.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value
        self.tmp.cleanup()
    def test_list_apps(self):
        apps = core.list_apps()
        self.assertEqual([a.app_id for a in apps], ['zen'])
        self.assertEqual(apps[0].name, 'Zen Browser')
    def test_set_and_reset(self):
        prepared = core.set_override('zen', str(self.icon), 1.0)
        self.assertEqual(Path(prepared).parent, core.icons_dir())
        self.assertTrue(Path(prepared).is_file())
        config = core.load_config()
        self.assertEqual(config['overrides']['zen'], prepared)
        self.assertEqual(config['sources']['zen'], str(self.icon))
        dest = core.user_apps_dir() / 'zen.desktop'
        self.assertTrue(dest.is_file())
        self.assertIn('Icon=' + prepared, dest.read_text(encoding='utf-8'))
        core.reset_override('zen')
        self.assertEqual(core.load_config()['overrides'], {})
        self.assertFalse(dest.exists())
    def test_scale_renders_png(self):
        prepared = core.set_override('zen', str(self.icon), 1.5)
        self.assertTrue(prepared.endswith('.png'))
        with Image.open(prepared) as im:
            self.assertEqual(im.size, (1024, 1024))
    def test_import_shima(self):
        shell = {'inir': {'appearance': {'appIconOverrides': {'zen': str(self.icon)}, 'appIconSizes': {'zen': 1.2}}}}
        path = self.root / 'shell.json'
        path.write_text(json.dumps(shell), encoding='utf-8')
        count = core.import_shima(path)
        self.assertEqual(count, 1)
        self.assertIn('zen', core.load_config()['overrides'])

    def test_repeated_apply_keeps_size_and_replaces_action_icons(self):
        desktop = chr(10).join([
            '[Desktop Entry]', 'Name=Zen Browser', 'Exec=zen', 'Icon=zen-original', 'Type=Application', '',
            '[Desktop Action new]', 'Name=New Window', 'Exec=zen --new-window', 'Icon=zen-original', '',
        ])
        (self.sys_dir / 'zen.desktop').write_text(desktop, encoding='utf-8')
        def width(path):
            with Image.open(path) as im:
                bbox = im.convert('RGBA').getchannel('A').getbbox()
            return bbox[2] - bbox[0]
        prepared = core.set_override('zen', str(self.icon), 0.8)
        widths = [width(prepared)]
        for _ in range(3):
            prepared = core.set_override('zen', prepared, 0.8)
            widths.append(width(prepared))
        self.assertEqual(widths, [410, 410, 410, 410])
        dest = core.user_apps_dir() / 'zen.desktop'
        text = dest.read_text(encoding='utf-8')
        icons = [line[5:] for line in text.splitlines() if line.startswith('Icon=')]
        self.assertEqual(icons, [prepared, prepared])
        self.assertNotIn('zen-original', text)
        app = next(a for a in core.list_apps() if a.app_id == 'zen')
        self.assertEqual(app.icon, prepared)
        self.assertTrue(app.managed)
        self.assertEqual(core.load_config()['sources']['zen'], str(self.icon))

    def test_exact_desktop_id_wins_over_suffix_match(self):
        other = chr(10).join(['[Desktop Entry]', 'Name=Other Zen', 'Exec=other', 'Icon=other', 'Type=Application', ''])
        (self.sys_dir / 'com.example.zen.desktop').write_text(other, encoding='utf-8')
        core.set_override('zen', str(self.icon), 1.0)
        self.assertTrue((core.user_apps_dir() / 'zen.desktop').is_file())
        self.assertFalse((core.user_apps_dir() / 'com.example.zen.desktop').exists())

    def test_scale_roundtrip_uses_original_pixels_with_padding(self):
        image = Image.new('RGBA', (120, 80))
        image.paste('red', (15, 5, 95, 55))
        image.save(self.icon)
        first = core.set_override('zen', self.icon, 1)
        reference = Path(first).read_bytes()
        value = first
        for scale in [1, 0.5, 1.65, 2, 1]:
            value = core.set_override('zen', value, scale)
            with Image.open(value) as frame:
                left, top, right, bottom = frame.getchannel('A').point(lambda alpha: alpha >= 128).getbbox()
                expected = core.BASE * scale * 80 / 120
                self.assertAlmostEqual(right - left, expected, delta=2)
        self.assertEqual(value, first)
        self.assertEqual(Path(value).read_bytes(), reference)

    def test_source_can_be_missing_after_download(self):
        first = core.set_override('zen', self.icon, 0.6)
        self.icon.unlink()
        second = core.set_override('zen', first, 1.6)
        self.assertEqual(core.load_config()['sources']['zen'], str(self.icon))
        with Image.open(second) as frame:
            self.assertEqual(frame.getbbox(), (102, 102, 921, 921))
        Path(second).unlink()
        self.assertEqual(core.sync(), [])
        self.assertTrue(Path(second).is_file())

    def test_legacy_source_is_never_replaced_by_its_render(self):
        core.icons_dir().mkdir(parents=True)
        original = core.icons_dir() / 'zen.png'
        image = Image.new('RGBA', (1024, 1024))
        image.paste('red', (225, 228, 790, 793))
        image.save(original)
        before = original.read_bytes()
        core.save_config({'overrides': {'zen': str(original)}, 'scales': {'zen': 1.2}})
        core.sync()
        self.assertEqual(core.load_config()['overrides']['zen'], str(original))
        first = core.set_override('zen', original, 1.2)
        second = core.set_override('zen', first, 1.8)
        self.assertEqual(core.set_override('zen', second, 1.2), first)
        self.assertEqual(original.read_bytes(), before)
        self.assertEqual(core.load_config()['sources']['zen'], str(original))

    def test_noop_apply_and_sync_do_not_replace_live_files(self):
        first = Path(core.set_override('zen', self.icon, 1.2))
        dest = core.user_apps_dir() / 'zen.desktop'
        def state():
            return [(p.stat().st_ino, p.stat().st_mtime_ns) for p in (dest, first, core.config_path())]
        before = state()
        self.assertEqual(core.sync(), [])
        self.assertEqual(core.set_override('zen', first, 1.2), str(first))
        self.assertEqual(before, state())
        os.utime(first, (0, 0))
        second = core.set_override('zen', first, 0.7)
        self.assertTrue(first.exists())
        self.assertIn('Icon=' + second, dest.read_text())
        dest.unlink()
        self.assertEqual(core.sync(), [])
        self.assertIn('Icon=' + second, dest.read_text())

    def test_invalid_new_file_does_not_change_override(self):
        first = core.set_override('zen', self.icon, 1.3)
        with self.assertRaises(FileNotFoundError):
            core.set_override('zen', self.root / 'absent.png')
        self.assertEqual(core.load_config()['overrides']['zen'], first)
        self.assertTrue(Path(first).is_file())

    def test_reset_restores_user_entry_and_localized_icons(self):
        dest = core.user_apps_dir() / 'zen.desktop'
        dest.parent.mkdir(parents=True)
        original = '[Desktop Entry]\nName=Local\nExec=custom\nIcon = old\nIcon[ru]=localized\n'
        dest.write_text(original)
        dest.chmod(0o755)
        core.set_override('zen', self.icon)
        second = core.set_override('zen', self.icon, 1.3)
        self.assertIn('Icon[ru]=' + second, dest.read_text())
        self.assertIn('Exec=custom', dest.read_text())
        self.assertNotIn('old', dest.read_text())
        core.reset_override('zen')
        self.assertEqual(dest.read_text(), original)
        self.assertTrue(os.access(dest, os.X_OK))

    def test_corrupt_config_never_removes_active_desktop_file(self):
        core.set_override('zen', self.icon)
        dest = core.user_apps_dir() / 'zen.desktop'
        core.config_path().write_text('{')
        with self.assertRaises(ValueError):
            core.sync()
        self.assertTrue(dest.exists())

    def test_url_replaces_existing_file_and_survives_cache_cleanup(self):
        from unittest.mock import patch
        core.set_override('zen', self.icon)
        url = 'https://example.com/new.png'
        with patch.dict(os.environ, XDG_CACHE_HOME=str(self.root / 'cache')):
            cached = core.download_path(url)
            cached.parent.mkdir(parents=True)
            Image.new('RGB', (32, 32), 'blue').save(cached)
            first = core.set_override('zen', url)
            cached.unlink()
            result = core.set_override('zen', first, 1.4)
            self.assertEqual(core.load_config()['sources']['zen'], url)
            with Image.open(result) as image:
                self.assertEqual(image.getpixel((512, 512)), (0, 0, 255, 255))

    def test_independent_icons(self):
        dock = core.set_override('zen', self.icon, 1.4)
        other = self.root / 'blue.png'
        Image.new('RGBA', (120, 120), 'blue').save(other)
        icon = core.set_tray('zen', other, 0.8, ['zen'])
        desktop = core.user_apps_dir() / 'zen.desktop'
        self.assertIn(dock, desktop.read_text())
        self.assertNotEqual(dock, icon)
        os.utime(icon, (0, 0))
        core.reset_override('zen')
        self.assertTrue(Path(icon).exists())
        self.assertFalse(desktop.exists())
        self.assertEqual(core.load_config()['trayIcons']['scales']['zen'], 0.8)
        dock = core.set_override('zen', self.icon, 1.1)
        self.assertEqual(core.load_config()['trayIcons']['overrides']['zen'], icon)
        core.reset_tray('zen')
        self.assertIn(dock, desktop.read_text())
        self.assertFalse(core.load_config()['tray'])

    def test_old_tray_migration(self):
        first = core.set_override('zen', self.icon, 1.1)
        cfg = core.load_config()
        cfg['tray'] = {'zen': ['zen']}
        core.save_config(cfg)
        core.set_override('zen', self.icon, 1.5)
        self.assertEqual(core.load_config()['trayIcons']['overrides']['zen'], first)

    def test_desktops(self):
        from iconize import tray
        for session in ('KDE', 'GNOME', 'XFCE', 'Hyprland', 'sway'):
            self.assertEqual(tray.desktop({'XDG_CURRENT_DESKTOP':session}).lower(), session.lower())
        self.assertEqual(tray.desktop({'DESKTOP_SESSION':'ubuntu:GNOME'}), 'GNOME')

    def test_zoom_past_canvas_and_back(self):
        image = Image.new('RGBA', (120, 120))
        image.paste('blue', (30, 30, 90, 90))
        image.save(self.icon)
        first = core.set_override('zen', self.icon, 2)
        value = first
        for scale in (2.5, 3, 3, 2):
            value = core.set_override('zen', value, scale)
            with Image.open(value) as frame:
                left, top, right, bottom = frame.getchannel('A').point(lambda a: a >= 128).getbbox()
                self.assertEqual(frame.size, (1024, 1024))
                self.assertAlmostEqual(right - left, 256 * scale, delta=2)  # Lanczos edge interpolation
                self.assertEqual(left + right, 1024)
            self.assertEqual(core.load_config()['scales']['zen'], scale)
        self.assertEqual(first, value)

    def test_tray_and_import_zoom(self):
        path = core.set_tray('zen', self.icon, 3, ['zen'])
        self.assertEqual(core.load_config()['trayIcons']['scales']['zen'], 3)
        Path(path).unlink()
        self.assertEqual(core.sync(), [])
        self.assertTrue(Path(path).exists())
        shell = self.root / 'shell.json'
        shell.write_text(json.dumps({'inir': {'appearance': {
            'appIconOverrides': {'zen': str(self.icon)}, 'appIconSizes': {'zen': 2.75}}}}))
        core.import_shima(shell)
        self.assertEqual(core.load_config()['scales']['zen'], 2.75)

    def test_sync_exit_code(self):
        from iconize import cli
        from unittest.mock import patch
        with patch.object(core, 'sync', return_value=['missing icon']), patch('sys.stderr'), patch('sys.stdout'):
            self.assertEqual(cli.main(['sync']), 1)

    def test_reject_invalid_scale(self):
        for value in (float('nan'), float('inf'), 0, -1):
            with self.assertRaises(ValueError):
                core.set_override('zen', self.icon, value)

if __name__ == '__main__':
    unittest.main()
