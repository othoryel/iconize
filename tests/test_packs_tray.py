import json
import os
import tempfile
import unittest
from unittest.mock import patch

from iconize import core, providers, tray


class PacksTest(unittest.TestCase):
    def test_wintence_profile_and_shortcut(self):
        with patch.object(providers.urllib.request, 'urlopen', side_effect=AssertionError):
            hits = providers.search_all('https://macosicons.com/u/wintence/')
            self.assertEqual(hits, providers.search_all('@wintence'))
            self.assertEqual(len(set(h.download_url for h in hits)), 29)
            self.assertIn('Discord', {hit.title for hit in hits})

    def test_bundled_authors(self):
        with patch.object(providers.urllib.request, 'urlopen', side_effect=AssertionError):
            authors = providers.authors()
            self.assertGreaterEqual(len(authors), 26)
            self.assertEqual(authors['wintence'], 29)
            urls = set()
            for author, count in authors.items():
                hits = providers.search_all('@' + author.upper())
                self.assertEqual(count, len(hits))
                for hit in hits:
                    self.assertEqual(hit.subtitle, '@' + author)
                    self.assertIn(hit.ext, ('png', 'icns'))
                    self.assertTrue(hit.download_url.lower().endswith('.' + hit.ext))
                    urls.add(hit.download_url)
            self.assertGreaterEqual(len(urls), 1250)

    def test_cross_author_search(self):
        hits = providers.search_macosicons('Discord', 8)
        self.assertEqual(len(hits), 8)
        self.assertGreater(len({h.subtitle for h in hits}), 3)
        self.assertIn('@wintence', {h.subtitle for h in hits})
        self.assertEqual(providers.search_macosicons('  '), [])

    def test_author_filter_and_download_hosts(self):
        rows = [dict(appName=1, usersName=2, approved=3, isHidden=4, highResPngUrl=5,
                     lowResPngUrl=6), 'App', 'alice', True, False,
                'https://s3-new.macosicons.com/a.png', 'https://s3-new.macosicons.com/b.png']
        def parse(user):
            return providers.parse_profile('<script id="__NUXT_DATA__">' + json.dumps(rows) + '</script>', user)
        self.assertEqual(len(parse('alice')), 1)
        self.assertFalse(parse('bob'))
        rows[5] = 'https://example.com/image.png'
        self.assertFalse(parse('alice'))

    def test_other_sources(self):
        with patch.object(providers, '_url_exists', return_value=True):
            self.assertTrue(providers.search_selfhst('Discord')[0].download_url.endswith('/discord.png'))
            self.assertTrue(providers.search_papirus('Discord')[0].download_url.endswith('/discord.svg'))
        with patch.object(providers, '_get_json', return_value={'results': []}) as fetch:
            providers.search_ios('Discord')
            self.assertIn('entity=software', fetch.call_args.args[0])


class TrayTest(unittest.TestCase):
    SAMPLE_TRAY = '''pragma Singleton

import QtQuick
import Quickshell
import Ryoku.Ui
import Ryoku.Ui.Singletons

Singleton {
    id: root

    property var items: []

    function apply(frame) {
        root.items = frame && Array.isArray(frame.items) ? frame.items : [];
    }
}
'''

    def _setup(self, tmp):
        root = core.Path(tmp)
        base_file = root / 'base/quickshell/shell/services/Tray.qml'
        base_file.parent.mkdir(parents=True)
        base_file.write_text(self.SAMPLE_TRAY)
        env = {
            'XDG_CONFIG_HOME': str(root / 'config'),
            'XDG_DATA_HOME': str(root / 'data'),
            'XDG_CACHE_HOME': str(root / 'cache'),
            'XDG_RUNTIME_DIR': str(root / 'run'),
            'ICONIZE_RYOKU_BASE': str(root / 'base'),
            'APP_ICON_SWITCHER_SEARCH_DIRS': str(root / 'data'),
        }
        (root / 'run').mkdir()
        return root, env, base_file

    def test_render_ryoku_tray_hook_is_idempotent(self):
        rendered = tray.render_ryoku_tray(self.SAMPLE_TRAY)
        self.assertEqual(rendered.count(tray.BEGIN), 1)
        self.assertEqual(rendered.count('import Quickshell.Io'), 1)
        self.assertIn('iconizeApply', rendered)
        self.assertIn('/iconize/config.json', rendered)
        self.assertIn('root.items = root.iconizeApply(', rendered)
        self.assertEqual(tray.render_ryoku_tray(rendered), rendered)

    def test_install_uses_overlay_and_heals_after_base_update(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, env, base_file = self._setup(tmp)
            with patch.dict(os.environ, env):
                self.assertEqual(tray.backend(), 'ryoku')
                self.assertTrue(tray.supported())
                self.assertTrue(tray.install(reload=False))
                status = tray.status()
                overlay = core.Path(status['overlay'])
                live = core.Path(status['live'])
                self.assertTrue(overlay.is_file())
                self.assertEqual(overlay.read_text().count(tray.BEGIN), 1)
                self.assertFalse(live.exists() and tray.BEGIN in live.read_text())
                self.assertTrue(status['overlay_installed'])
                self.assertFalse(status['stale'])
                self.assertFalse(tray.install(reload=False))

                base_file.write_text(self.SAMPLE_TRAY + '// upstream tray change\n')
                self.assertTrue(tray.status()['stale'])
                self.assertTrue(tray.heal(reload=False))
                healed = overlay.read_text()
                self.assertIn('// upstream tray change', healed)
                self.assertEqual(healed.count(tray.BEGIN), 1)
                self.assertFalse(tray.status()['stale'])

                (core.config_path().parents[1] / 'discord.desktop').write_text(
                    '[Desktop Entry]\nName=Discord\nIcon=discord\n')
                core.set_tray('discord', 'custom', 1.0, tray.aliases('discord', 'Discord'))
                self.assertEqual(core.load_config()['tray'], {'discord': ['discord']})
                core.reset_tray('discord')
                self.assertFalse(core.load_config()['tray'])

    def test_manual_overlay_fork_is_not_overwritten(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, env, _base_file = self._setup(tmp)
            with patch.dict(os.environ, env):
                overlay = core.Path(tray.status()['overlay'])
                overlay.parent.mkdir(parents=True)
                overlay.write_text('// manual fork, hands off\n')
                self.assertTrue(tray.status()['conflict'])
                with self.assertRaises(ValueError):
                    tray.install(reload=False)
                self.assertEqual(overlay.read_text(), '// manual fork, hands off\n')

    def test_heal_restores_palette_module_imported_by_overlay(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, env, _base_file = self._setup(tmp)
            dock = root / 'config/quickshell/shell/modules/bar/barstyles/python/dock/Dock.qml'
            dock.parent.mkdir(parents=True)
            dock.write_text('import QtQuick\nimport IconizePalette as Iconize\nItem {}\n')
            with patch.dict(os.environ, env):
                self.assertTrue(tray.heal(reload=False))
                module = root / 'config/ryoku/user_edits/quickshell/IconizePalette'
                self.assertTrue((module / 'Palette.qml').is_file())
                self.assertTrue((root / 'config/quickshell/IconizePalette/Palette.qml').is_file())
                self.assertFalse(tray.heal(reload=False))

    def test_generic_sni_capability_and_theme_override(self):
        from PIL import Image
        with tempfile.TemporaryDirectory() as tmp:
            root, env, _base_file = self._setup(tmp)
            with patch.dict(os.environ, env):
                icon = root / 'steam-custom.png'
                Image.new('RGBA', (128, 128), (20, 120, 220, 255)).save(icon)
                config = core.load_config()
                config['tray'] = {'steam': ['steam']}
                config['trayIcons'] = {
                    'overrides': {'steam': str(icon)},
                    'sources': {'steam': str(icon)},
                    'scales': {},
                }
                core.save_config(config)
                steam = {'id': 'steam', 'title': 'Steam', 'iconName': 'steam_tray_mono',
                         'service': ':1.90/org/ayatana/NotificationItem/steam'}
                discord = {'id': 'discord', 'title': 'Discord', 'iconName': '',
                           'iconPixmap': True, 'service': ':1.108/StatusNotifierItem'}
                self.assertEqual(tray.capability(steam), 'theme')
                self.assertEqual(tray.capability(discord), 'pixmap')
                paths = tray.publish_theme_overrides([steam, discord], update_cache=False)
                self.assertTrue(paths)
                self.assertTrue(all(path.is_file() for path in paths))
                self.assertTrue(any(path.name == 'steam_tray_mono.png' for path in paths))
                self.assertFalse(any('discord' in path.name for path in paths))
                self.assertEqual(tray.publish_theme_overrides([], update_cache=False), [])
                self.assertFalse(any(path.exists() for path in paths))

    def test_generic_sni_palette_recolors_theme_icon_without_override(self):
        from PIL import Image
        with tempfile.TemporaryDirectory() as tmp:
            root, env, _base_file = self._setup(tmp)
            with patch.dict(os.environ, env):
                original = root / 'steam_tray_mono.png'
                image = Image.new('RGBA', (128, 128), (0, 0, 0, 255))
                for x in range(64, 128):
                    for y in range(128):
                        image.putpixel((x, y), (255, 255, 255, 255))
                image.save(original)
                config = core.load_config()
                config['palette'] = {'colors': ['#000000', '#FFFFFF'], 'tray': True, 'discrete': True}
                core.save_config(config)
                steam = {'id': 'steam', 'title': 'Steam', 'iconName': 'steam_tray_mono',
                         'iconPath': str(original),
                         'service': ':1.90/org/ayatana/NotificationItem/steam'}
                paths = tray.publish_theme_overrides([steam], update_cache=False)
                self.assertTrue(paths)
                with Image.open(paths[0]) as published:
                    frame = published.convert('RGBA')
                    self.assertEqual(frame.getpixel((0, 0)), (0, 0, 0, 255))
                    self.assertEqual(frame.getpixel((frame.width - 1, 0)), (255, 255, 255, 255))

    def test_sni_pixmap_is_decoded_for_preview(self):
        with tempfile.TemporaryDirectory() as tmp:
            _root, env, _base_file = self._setup(tmp)
            with patch.dict(os.environ, env):
                item = tray._sni_item(':1.108/StatusNotifierItem', {
                    'Id': 'discord',
                    'Title': 'Discord',
                    'IconName': '',
                    'IconThemePath': '',
                    'Status': 'Active',
                    'Category': 'ApplicationStatus',
                    'IconPixmap': [(2, 1, bytes([255, 255, 0, 0, 255, 0, 0, 255]))],
                })
                self.assertEqual(item['id'], 'discord')
                self.assertEqual(tray.capability(item), 'pixmap')
                self.assertTrue(core.Path(item['iconPath']).is_file())
