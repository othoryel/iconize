import base64
import copy
from pathlib import Path
from unittest.mock import patch
from PIL import Image
import test_core
from iconize import core, library


class LibraryTest(test_core.unittest.TestCase):
    setUp = test_core.CoreTest.setUp
    tearDown = test_core.CoreTest.tearDown
    def test_normalize_transparent_padding(self):
        image = Image.new('RGBA', (100, 100))
        image.paste((255, 0, 0, 255), (40, 30, 60, 70))
        image.save(self.icon)
        path = library.normalized(str(self.icon))
        self.assertEqual(core.icon_frame(path).size, (20, 40))
        self.assertEqual(library.normalized(path), path)

    def test_empty_alpha_rejected(self):
        Image.new('RGBA', (20, 20)).save(self.icon)
        with self.assertRaises(ValueError):
            library.normalized(str(self.icon))

    def test_pack_round_trip_without_original(self):
        core.set_override('zen', str(self.icon), 1.3)
        core.set_tray('chat', str(self.icon), 1.2, ['chat'])
        data = library.pack('Night')
        export = self.root / 'night.iconize'
        library.export_pack(data, export)
        self.icon.unlink()
        core.reset_all()
        imported = library.import_pack(export)
        library.apply_pack(imported, {i: e['app_id'] for i, e in enumerate(imported['entries'])})
        config = core.load_config()
        self.assertEqual(config['scales']['zen'], 1.3)
        self.assertEqual(config['trayIcons']['scales']['chat'], 1.2)
        self.assertTrue(Path(config['overrides']['zen']).exists())

    def test_history_immutable_and_undo(self):
        core.set_override('zen', str(self.icon), 1.2)
        Image.new('RGBA', (64, 64), 'blue').save(self.icon)
        core.set_override('zen', str(self.icon), 1.5)
        library.undo()
        config = core.load_config()
        self.assertEqual(config['scales']['zen'], 1.2)
        self.assertEqual(core.icon_frame(config['overrides']['zen']).getpixel((256, 256))[:3], (255, 0, 0))

    def test_batch_single_undo_preserves_palette(self):
        config = core.load_config()
        config['palette'] = {'custom': 'keep'}
        core.save_config(config)
        core.set_override('zen', str(self.icon))
        count = len(library.read('history', []))
        library.batch(core.list_apps(), scale=1.6)
        self.assertEqual(len(library.read('history', [])), count + 1)
        library.undo()
        self.assertEqual(core.load_config()['scales'], {})
        self.assertEqual(core.load_config()['palette'], {'custom': 'keep'})

    def test_reset_preserves_palette(self):
        config = core.load_config()
        config['palette'] = {'custom': 'keep'}
        core.save_config(config)
        core.reset_all()
        self.assertEqual(core.load_config()['palette'], {'custom': 'keep'})

    def test_import_rejects_bad_data_without_changes(self):
        core.set_override('zen', str(self.icon))
        data = library.pack('test')
        data['entries'][0]['app_id'] = '../../escape'
        before = core.load_config()
        with self.assertRaises(ValueError):
            library.apply_pack(data, {0: 'zen'})
        self.assertEqual(core.load_config(), before)
        data['entries'][0]['app_id'] = 'zen'
        data['entries'][0]['image'] = base64.b64encode(b'not png').decode()
        with self.assertRaises(OSError):
            library.validate_pack(data)

    def test_batch_failure_keeps_config(self):
        core.set_override('zen', str(self.icon))
        before = core.load_config()
        apps = core.list_apps()
        apps.append(core.DesktopApp('missing', 'Missing', '/does/not/exist', '', ''))
        with self.assertRaises(OSError):
            library.batch(apps, normalize=True)
        self.assertEqual(core.load_config(), before)

    def test_favorite_survives_cache_removal_and_deduplicates(self):
        library.favorite(str(self.icon), 'Icon', 'https://example.test', 'Author')
        library.favorite(str(self.icon), 'Icon')
        self.icon.unlink()
        items = library.read('favorites', [])
        self.assertEqual(len(items), 1)
        self.assertTrue(Path(items[0]['path']).exists())
        self.assertEqual(items[0]['author'], 'Author')

    def test_skip_missing_pack_entry(self):
        core.set_override('zen', str(self.icon))
        data = library.pack('test')
        core.reset_all()
        library.apply_pack(data, {})
        self.assertEqual(core.load_config()['overrides'], {})

    def test_failed_sync_rolls_back(self):
        core.set_override('zen', str(self.icon))
        before = core.load_config()
        with patch.object(core, 'sync', side_effect=[['failure'], []]):
            with self.assertRaises(RuntimeError):
                library.batch(core.list_apps(), scale=1.7)
        self.assertEqual(core.load_config(), before)

    def test_tray_after_reset_and_undo_to_empty(self):
        core.set_tray('chat', str(self.icon), 1.2, ['chat'])
        core.reset_all()
        self.assertEqual(core.tray_settings(core.load_config())['overrides'], {})
        core.set_tray('chat', str(self.icon), 1.3, ['chat'])
        library.undo()
        self.assertEqual(core.tray_settings(core.load_config())['overrides'], {})
        core.set_tray('chat', str(self.icon), 1.4, ['chat'])
        self.assertEqual(core.load_config()['trayIcons']['scales']['chat'], 1.4)
