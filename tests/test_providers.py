import os
import sys
import tempfile
import unittest
import urllib.request
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from iconize import core, providers


class ProvidersTest(unittest.TestCase):
    def test_apple_search_forces_1024_png(self):
        payload = {'results': [{
            'trackName': 'WhatsApp',
            'artistName': 'WhatsApp Inc.',
            'artworkUrl100': 'https://example.com/a/100x100bb.jpg',
            'artworkUrl512': 'https://example.com/a/512x512bb.jpg',
            'trackViewUrl': 'https://apps.apple.com/app/whatsapp',
        }, {'trackName': '', 'artworkUrl512': 'https://example.com/x.png'}]}
        with mock.patch.object(providers, '_get_json', return_value=payload):
            hits = providers.search_apple('whatsapp')
        self.assertEqual(len(hits), 1)
        self.assertEqual(hits[0].provider, 'apple')
        self.assertTrue(hits[0].download_url.endswith('/1024x1024bb.png'))

    def test_snapcraft_search_picks_largest_icon(self):
        payload = {'results': [{'name': 'telegram-desktop', 'snap': {
            'title': 'Telegram', 'summary': 'Messaging',
            'media': [
                {'type': 'icon', 'url': 'https://example.com/64.png', 'width': 64},
                {'type': 'screenshot', 'url': 'https://example.com/shot.jpg', 'width': 2880},
                {'type': 'icon', 'url': 'https://example.com/512.png', 'width': 512},
            ]}}]}
        with mock.patch.object(providers, '_get_json', return_value=payload):
            hits = providers.search_snapcraft('telegram')
        self.assertEqual(len(hits), 1)
        self.assertEqual(hits[0].download_url, 'https://example.com/512.png')

    def test_flathub_search_parses_hits(self):
        payload = {'hits': [{'name': 'Telegram', 'app_id': 'org.telegram.desktop',
                             'icon': 'https://example.com/t.png', 'summary': 'Chat'}]}
        with mock.patch.object(providers, '_post_json', return_value=payload):
            hits = providers.search_flathub('telegram')
        self.assertEqual(len(hits), 1)
        self.assertEqual(hits[0].provider, 'flathub')

    def test_dashboard_search_checks_slug_variants(self):
        def exists(url):
            return url.endswith('/png/telegram.png')
        with mock.patch.object(providers, '_url_exists', side_effect=exists):
            hits = providers.search_dashboard('Telegram')
        self.assertEqual(len(hits), 1)
        self.assertEqual(hits[0].ext, 'png')

    def test_wikimedia_filters_small_and_offtopic(self):
        payload = {'query': {'pages': {
            '1': {'title': 'File:Telegram logo.png', 'index': 1, 'imageinfo': [{
                'url': 'https://example.com/t.png?x=1', 'thumburl': 'https://example.com/t-256.png?x=1',
                'width': 512, 'height': 512, 'mime': 'image/png'}]},
            '2': {'title': 'File:Telegram tiny.png', 'index': 2, 'imageinfo': [{
                'url': 'https://example.com/s.png', 'width': 50, 'height': 50,
                'mime': 'image/png'}]},
            '3': {'title': 'File:Random cat.png', 'index': 3, 'imageinfo': [{
                'url': 'https://example.com/c.png', 'width': 512, 'height': 512,
                'mime': 'image/png'}]},
        }}}
        with mock.patch.object(providers, '_get_json', return_value=payload):
            hits = providers.search_wikimedia('telegram')
        self.assertEqual(len(hits), 1)
        self.assertEqual(hits[0].download_url, 'https://example.com/t.png')

    def test_openverse_search(self):
        payload = {'results': [{
            'title': 'Telegram icon', 'url': 'https://example.com/t.png',
            'thumbnail': 'https://example.com/thumb/', 'filetype': 'png',
            'width': 512, 'license': 'cc0',
            'foreign_landing_url': 'https://example.com/page'}]}
        with mock.patch.object(providers, '_get_json', return_value=payload):
            hits = providers.search_openverse('telegram')
        self.assertEqual(len(hits), 1)
        self.assertIn('CC0', hits[0].subtitle)

    def test_simpleicons_catalog_search(self):
        catalog = [{'title': 'Telegram', 'slug': 'telegram', 'hex': '26A5E4'},
                   {'title': 'Telepath', 'slug': 'telepath', 'hex': '000000'}]
        with mock.patch.object(providers, '_get_catalog', return_value=catalog):
            hits = providers.search_simpleicons('telegram')
        self.assertEqual([h.title for h in hits], ['Telegram'])
        self.assertTrue(hits[0].download_url.endswith('/icons/telegram.svg'))

    def test_devicon_catalog_search(self):
        catalog = [{'name': 'firefox', 'altnames': ['mozillafirefox'],
                    'versions': {'svg': ['original', 'plain']}}]
        with mock.patch.object(providers, '_get_catalog', return_value=catalog):
            hits = providers.search_devicon('firefox')
        self.assertEqual(len(hits), 1)
        self.assertIn('firefox-original.svg', hits[0].download_url)

    def test_iconify_search_builds_svg_urls(self):
        payload = {'icons': ['logos:firefox', 'no-colon-here', 42]}
        with mock.patch.object(providers, '_get_json', return_value=payload):
            hits = providers.search_iconify('firefox')
        self.assertEqual(len(hits), 1)
        self.assertEqual(hits[0].ext, 'svg')
        self.assertIn('/logos/firefox.svg', hits[0].download_url)

    def test_search_all_survives_providers_down_and_dedupes(self):
        hit = providers.IconHit('apple', 'Telegram', 'LLP', 'p', 'https://example.com/t.png', 'png')
        names = ['search_macosicons', 'search_ios', 'search_selfhst', 'search_papirus', 'search_apple', 'search_snapcraft', 'search_flathub',
                 'search_dashboard', 'search_wikimedia', 'search_openverse',
                 'search_simpleicons', 'search_devicon', 'search_iconify']
        patches = []
        for name in names:
            if name == 'search_apple':
                patches.append(mock.patch.object(providers, name, return_value=[hit]))
            elif name == 'search_snapcraft':
                patches.append(mock.patch.object(providers, name, return_value=[hit]))
            else:
                patches.append(mock.patch.object(providers, name, side_effect=TimeoutError))
        for patch in patches:
            patch.start()
        try:
            self.assertEqual(providers.search_all('telegram'), [hit])
        finally:
            for patch in patches:
                patch.stop()

    def test_short_query_searches_nothing(self):
        self.assertEqual(providers.search_apple('a'), [])
        self.assertEqual(providers.search_iconify(''), [])
        self.assertEqual(providers.search_snapcraft('x'), [])


class DownloadCacheTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.old = os.environ.get('XDG_CACHE_HOME')
        os.environ['XDG_CACHE_HOME'] = self.tmp.name

    def tearDown(self):
        if self.old is None:
            os.environ.pop('XDG_CACHE_HOME', None)
        else:
            os.environ['XDG_CACHE_HOME'] = self.old
        self.tmp.cleanup()

    def test_download_is_cached_by_url(self):
        calls = []

        class FakeResponse:
            def __enter__(self):
                return self

            def __exit__(self, *exc):
                return False

            def read(self, _limit):
                return b'fake-png-bytes'

        def fake_urlopen(request, timeout=None):
            calls.append(request.full_url)
            return FakeResponse()

        with mock.patch.object(urllib.request, 'urlopen', fake_urlopen):
            first = core.download_url('https://example.com/icon.png')
            second = core.download_url('https://example.com/icon.png')
        self.assertEqual(first, second)
        self.assertEqual(first.read_bytes(), b'fake-png-bytes')
        self.assertEqual(len(calls), 1)

    def test_download_rejects_bad_url(self):
        with self.assertRaises(ValueError):
            core.download_url('file:///etc/passwd')


if __name__ == '__main__':
    unittest.main()
