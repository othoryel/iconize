"""Integration boundaries shared by the streamed and native Quickshell trays."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import unittest
from unittest.mock import patch

from iconize import core, tray


SHARED = '''pragma Singleton
import QtQuick
import Quickshell

Singleton {
    id: root
    property var items: []
    function apply(frame) {
        root.items = frame && Array.isArray(frame.items) ? frame.items : [];
    }
    function disconnectHost() {
        root.items = [];
    }
}
'''
IRIS = '''import QtQuick
import inir.services
Item {
    property var modelData
    property string icon: TrayService.getSafeIcon(modelData)
}
'''
SERVICE = '''pragma Singleton
import QtQuick
import Quickshell
Singleton {
    function getSafeIcon(item): string {
        return item ? item.icon : "";
    }
}
'''


class TrayIdentityTest(unittest.TestCase):
    def test_numeric_appindicator_id_changes_on_restart(self):
        item = {'id': '88fP4MzUb4', 'title': 'warp-taskbar',
                'service': ':1.27/org/ayatana/NotificationItem/88fP4MzUb4'}
        self.assertEqual(tray.live_apps([item], {})[0].app_id, 'warp-taskbar')

    def test_chromium_tooltip_identifies_both_hosts_and_ignores_second_line(self):
        item = tray._sni_item(':1.42/StatusNotifierItem', {
            'Id': 'chrome_status_icon_2', 'Title': '', 'IconName': 'status',
            'ToolTip': ('', [], 'ChatGPT\nNew reply', ''),
        })
        config = {'tray': {'ChatGPT': ['chatgpt']},
                  'trayIcons': {'overrides': {'ChatGPT': 'chat-custom'}}}
        self.assertEqual(tray.live_apps([item], config)[0].app_id, 'ChatGPT')
        self.assertEqual(tray._override_for(item, config), 'chat-custom')

    def test_exact_beta_id_beats_another_app_alias_when_title_changes(self):
        config = {'tray': {'other': ['fun.dotify.beta'], 'fun.dotify.Beta': ['dotify beta']},
                  'trayIcons': {'overrides': {'other': 'wrong', 'fun.dotify.Beta': 'beta-custom'}}}
        item = {'id': 'fun.dotify.Beta', 'title': 'Now playing', 'iconName': 'status'}
        self.assertEqual(tray.live_apps([item], config)[0].app_id, 'fun.dotify.Beta')
        self.assertEqual(tray._override_for(item, config), 'beta-custom')
        self.assertFalse(tray._override_for({'id': 'com.dotify.app', 'title': 'Dotify'}, config))


class TrayOverlayTest(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = root = Path(folder.name)
        store = root / 'store'
        self.overlay = root / 'config/ryoku/user_edits/quickshell'
        self.live = root / 'config/quickshell'
        self.iris = Path('inir/modules/iris/components/IrisBubbleFace.qml')
        self.store_face = store / self.iris
        self.store_face.parent.mkdir(parents=True)
        self.store_face.write_text(IRIS)
        self.store_face.with_name('qmldir').write_text(
            'module inir.modules.iris.components\nIrisBubbleFace 1.0 IrisBubbleFace.qml\n')
        services = store / 'inir/services'
        services.mkdir(parents=True)
        (services / 'TrayService.qml').write_text(SERVICE)
        (services / 'qmldir').write_text(
            'module inir.services\nsingleton TrayService 1.0 TrayService.qml\n')
        (root / 'run').mkdir(mode=0o700)
        env = {
            'XDG_CONFIG_HOME': str(root / 'config'),
            'XDG_DATA_HOME': str(root / 'data'),
            'XDG_CACHE_HOME': str(root / 'cache'),
            'XDG_STATE_HOME': str(root / 'state'),
            'XDG_RUNTIME_DIR': str(root / 'run'),
            'ICONIZE_RYOKU_BASE': str(root / 'base'),
            'ICONIZE_RYOKU_STORE_QML': str(store),
            'ICONIZE_NO_SYSTEMD': '1',
        }
        sandbox = patch.dict(os.environ, env)
        sandbox.start()
        self.addCleanup(sandbox.stop)
        tray.base_path().parent.mkdir(parents=True)
        tray.base_path().write_text(SHARED)

    def test_iris_face_and_module_survive_store_upgrade(self):
        tray.install(reload=False)
        overlay = self.overlay / self.iris
        self.assertFalse((self.overlay / "inir/services/qmldir").exists())
        self.assertTrue(overlay.is_file())
        self.assertTrue(overlay.with_name('qmldir').is_file())
        self.assertFalse((self.live / self.iris).exists())
        self.assertEqual(self.store_face.read_text(), IRIS)
        self.assertFalse(tray.install(reload=False))
        self.store_face.write_text(IRIS.replace('property string icon:', 'property string updatedIcon:'))
        self.assertTrue(tray.status()['stale'])
        self.assertTrue(tray.heal(reload=False))
        self.assertIn('property string updatedIcon:', overlay.read_text())
        self.assertFalse(tray.status()['stale'])

    def test_native_fork_blocks_publication_without_changing_user_file(self):
        overlay = self.overlay / self.iris
        overlay.parent.mkdir(parents=True)
        overlay.write_text('// manual tray\n')
        self.assertTrue(tray.status()['conflict'])
        with self.assertRaises(ValueError):
            tray.install(reload=False)
        self.assertEqual(overlay.read_text(), '// manual tray\n')
        self.assertFalse(tray.overlay_path().exists())

    def test_compatible_ryoku_update_with_multiline_frame(self):
        tray.base_path().write_text(SHARED.replace('frame && Array.isArray(frame.items) ? frame.items : [];',
                                                  'frame &&\n            Array.isArray(frame.items) ? frame.items : []'))
        self.assertTrue(tray.install(reload=False))
        self.assertFalse(tray.status()['stale'])

    def test_old_live_hook_is_not_reported_as_connected(self):
        tray.install(reload=False)
        shutil.copytree(self.overlay, self.live)
        self.assertTrue(tray.connected())
        tray.live_path().write_text(tray.BEGIN + '\n' + tray.END)
        self.assertFalse(tray.connected())

    @unittest.skipUnless(shutil.which('qs'), 'requires Quickshell')
    def test_quickshell_both_hosts_follow_changes_and_reset_from_raw_frame(self):
        tray.install(reload=False)
        tray.overlay_path().with_name('qmldir').write_text(
            'module shell.services\nsingleton Tray Tray.qml\n')
        config = {'overrides': {}, 'tray': {'ChatGPT': ['chatgpt']},
                  'trayIcons': {'overrides': {'ChatGPT': '/test/chat.png'}}}
        core.save_config(config, history=False)
        script = self.root / 'shell.qml'
        script.write_text(r'''
import QtQuick
import Quickshell
import shell.services
import inir.modules.iris.components
ShellRoot {
    property var nativeItem: ({ id: "chrome_status_icon_3", tooltipTitle: "ChatGPT\nReply", icon: "native" })
    IrisBubbleFace { id: face; modelData: nativeItem }
    Component.onCompleted: {
        Tray.apply({items: [{id:"chrome_status_icon_1", tooltip:{title:"ChatGPT"}, iconPath:"/host"}]})
        Tray.apply({items: [{id:"chrome_status_icon_2", tooltip:{title:"ChatGPT\nReply"}, iconPath:"/updated"}]})
    }
    Timer {
        repeat: true; running: true; interval: 25
        property string last: ""
        onTriggered: {
            const item = Tray.items[0] || {}
            const state = JSON.stringify([item.iconPath || "", item.iconName || "", face.icon])
            if (state !== last) console.log("OBSERVED", state)
            last = state
            if (item.iconPath === "/updated" && face.icon === "native") Tray.disconnectHost()
        }
    }
}
''')
        imports = os.pathsep.join((str(self.overlay), str(self.root / 'store')))
        env = {**os.environ, 'QML_IMPORT_PATH': imports,
               'QML2_IMPORT_PATH': imports, 'QT_QPA_PLATFORM': 'offscreen',
               'DBUS_SESSION_BUS_ADDRESS': 'unix:path=' + str(self.root / 'no-bus')}
        log = self.root / 'qs.log'
        with log.open('w') as stream, subprocess.Popen(
                ['qs', '--no-color', '-p', str(script)], env=env, stdout=stream,
                stderr=subprocess.STDOUT) as proc:
            try:
                read_from = 0
                def observe(expected):
                    nonlocal read_from
                    marker = 'OBSERVED ' + json.dumps(expected, separators=(',', ':'))
                    deadline = time.monotonic() + 5
                    while time.monotonic() < deadline and proc.poll() is None:
                        content = log.read_text()
                        if marker in content[read_from:]:
                            read_from = len(content)
                            return
                        time.sleep(0.025)
                    self.fail(f'Missing {marker}\n' + log.read_text())

                observe(['/test/chat.png', '', 'file:///test/chat.png'])
                config['trayIcons']['overrides']['ChatGPT'] = '/test/new #.png'
                core.save_config(config, history=False)
                observe(['/test/new%20%23.png', '', 'file:///test/new%20%23.png'])
                config['trayIcons']['overrides'].clear()
                core.save_config(config, history=False)
                observe(['/updated', '', 'native'])
                config['trayIcons']['overrides']['ChatGPT'] = '/test/disconnected.png'
                core.save_config(config, history=False)
                observe(['', '', 'file:///test/disconnected.png'])
            finally:
                proc.terminate()

    def test_watchers_include_ryoku_restart_and_store_updates(self):
        tray.install(reload=False)
        unit_dir = self.root / 'config/systemd/user'
        watch = (unit_dir / 'iconize-tray-heal.path').read_text()
        service = (unit_dir / 'iconize-tray-heal.service').read_text()
        self.assertIn('PathChanged=%t/ryoku-shell.sock', watch)
        self.assertIn('ConditionPathExists=%t/ryoku-shell.sock', service)
        self.assertIn('PathChanged=' + str(self.store_face), watch)
        self.assertIn('PathChanged=' + str(self.root / 'store'), watch)
        self.assertNotIn('PathExists=%t/ryoku-shell.sock', watch)
