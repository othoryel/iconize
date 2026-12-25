import io
from contextlib import redirect_stdout, redirect_stderr
import unittest
from unittest.mock import patch

from iconize import cli, core, palette, tray


class StudioCommands(unittest.TestCase):
    def run_cli(self, command):
        self.out = io.StringIO()
        with redirect_stdout(self.out), redirect_stderr(self.out):
            return cli.main(command)

    def test_set_dock_ensures_reactive_layer(self):
        with patch.object(core, 'set_override', return_value='/tmp/icon.png'), \
             patch.object(palette, 'ensure_dock') as ensure:
            self.assertEqual(self.run_cli(['set', 'fun.dotify.Beta', 'theme']), 0)
            ensure.assert_called_once_with()

    def test_live_tray_id_is_canonical_for_set_and_reset(self):
        item = {'id': 'fun.dotify.Beta', 'title': 'Dotify Beta'}
        with patch.object(tray, 'current_items', return_value=[item]), \
             patch.object(core, 'load_config', return_value={}), \
             patch.object(core, 'set_tray', return_value='theme') as set_tray, \
             patch.object(core, 'reset_tray') as reset, patch.object(tray, 'install'):
            self.assertEqual(self.run_cli(['tray', 'set', 'fun.dotify.beta', 'theme']), 0)
            self.assertEqual(set_tray.call_args.args[0], 'fun.dotify.Beta')
            self.assertEqual(self.run_cli(['tray', 'reset', 'fun.dotify.beta']), 0)
            reset.assert_called_once_with('fun.dotify.Beta')

    def test_reset_offline_uses_saved_id(self):
        with patch.object(tray, 'current_items', side_effect=OSError()), \
             patch.object(core, 'load_config', return_value={'trayIcons':{'overrides':{'Happ':'test'}}}), \
             patch.object(core, 'reset_tray') as reset, patch.object(tray, 'install'):
            self.assertEqual(self.run_cli(['tray', 'reset', 'happ']), 0)
            reset.assert_called_once_with('Happ')
