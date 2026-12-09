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
        self.assertEqual(prepared, str(self.icon.resolve()))
        config = core.load_config()
        self.assertEqual(config['overrides']['zen'], str(self.icon.resolve()))
        dest = core.user_apps_dir() / 'zen.desktop'
        self.assertTrue(dest.is_file())
        self.assertIn('Icon=' + str(self.icon.resolve()), dest.read_text(encoding='utf-8'))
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

if __name__ == '__main__':
    unittest.main()
