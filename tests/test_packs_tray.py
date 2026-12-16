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
    def test_install_idempotence_and_reset(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {
                'XDG_CONFIG_HOME': tmp, 'XDG_DATA_HOME': tmp, 'APP_ICON_SWITCHER_SEARCH_DIRS': tmp}):
            service = tray.service()
            service.parent.mkdir(parents=True)
            original = 'import Quickshell.Io\nSingleton {\n' + tray.ANCHOR + '\n        return "";\n    }\n}\n'
            service.write_text(original)
            tray.install()
            tray.install()
            self.assertEqual(service.read_text().count(tray.BEGIN), 1)
            self.assertEqual(service.with_suffix('.qml.before-iconize').read_text(), original)
            (core.config_path().parents[1] / 'discord.desktop').write_text('[Desktop Entry]\nName=Discord\nIcon=discord\n')
            core.set_tray('discord', 'custom', 1.0, tray.aliases('discord', 'Discord'))
            self.assertEqual(core.load_config()['tray'], {'discord': ['discord']})
            core.reset_tray('discord')
            self.assertFalse(core.load_config()['tray'])
