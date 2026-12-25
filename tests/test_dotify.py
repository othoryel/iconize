import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from PIL import Image

from iconize import core


class DotifyTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        system = root / 'system'
        system.mkdir()
        env = patch.dict(os.environ, {
            'APP_ICON_SWITCHER_SEARCH_DIRS': str(system),
            'XDG_CONFIG_HOME': str(root / 'config'),
            'XDG_DATA_HOME': str(root / 'data'),
        })
        env.start()
        self.addCleanup(env.stop)
        user_apps = core.user_apps_dir()
        user_apps.mkdir(parents=True)

        self.icon = root / 'fun.dotify.Beta.png'
        Image.new('RGBA', (16, 16), 'green').save(self.icon)
        self.beta = user_apps / 'fun.dotify.Beta.desktop'
        self.desktop = (
            '[Desktop Entry]\nType=Application\nName=Dotify Beta\n'
            'Exec=dotify-beta %U\nNoDisplay=true\nStartupWMClass=fun.dotify.Beta\n'
            f'Icon={self.icon}\n'
        )
        self.beta.write_text(self.desktop, encoding='utf-8')
        (system / 'Dotify.desktop').write_text(
            '[Desktop Entry]\nType=Application\nName=Dotify\nExec=dotify %u\n'
            'StartupWMClass=com.dotify.app\nIcon=dotify\n', encoding='utf-8')
        (user_apps / 'dotify-handler.desktop').write_text(
            '[Desktop Entry]\nType=Application\nName=Dotify\nExec=dotify %u\n'
            'NoDisplay=true\nMimeType=x-scheme-handler/dotify;\n', encoding='utf-8')
        (user_apps / 'hidden.desktop').write_text(
            self.desktop + 'Hidden=true\n', encoding='utf-8')

    def test_dock_lists_nodisplay_windows_and_skips_handlers_and_hidden_entries(self):
        apps = core.list_apps()
        self.assertEqual([(app.app_id, app.name, app.icon) for app in apps], [
            ('Dotify', 'Dotify', 'dotify'),
            ('fun.dotify.Beta', 'Dotify Beta', str(self.icon)),
        ])

    def test_managed_beta_stays_discoverable_and_reset_restores_original_launcher(self):
        prepared = core.set_override('fun.dotify.Beta', self.icon, 1.2)
        apps = {app.app_id: app for app in core.list_apps()}
        self.assertIn('fun.dotify.Beta', apps)
        self.assertEqual(apps['fun.dotify.Beta'].icon, prepared)
        self.assertEqual(apps['fun.dotify.Beta'].original_icon, str(self.icon))
        self.assertEqual(apps['Dotify'].icon, 'dotify')
        self.assertIn('NoDisplay=true', self.beta.read_text(encoding='utf-8'))
        core.reset_override('fun.dotify.Beta')
        self.assertEqual(self.beta.read_text(encoding='utf-8'), self.desktop)
