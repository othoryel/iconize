"""Palette hooks for the QML modules Ryoku imports from the store."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from iconize import core, palette, tray


class PaletteRyokuTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.directory = Path(tmp.name)
        self.store = self.directory / 'store with spaces'
        self.base = self.directory / 'base'
        self.config = self.directory / 'config'
        self.live = self.config / 'quickshell'
        self.overlay = self.config / 'ryoku/user_edits/quickshell'
        env = patch.dict(os.environ, {
            'XDG_CONFIG_HOME': str(self.config),
            'XDG_CACHE_HOME': str(self.directory / 'cache'),
            'ICONIZE_RYOKU_STORE_QML': str(self.store),
            'ICONIZE_RYOKU_BASE': str(self.base),
        })
        env.start()
        self.addCleanup(env.stop)

    def write(self, name, text):
        name.parent.mkdir(parents=True, exist_ok=True)
        name.write_text(text)

    def test_store_qmldir_exposes_local_tray_and_forwards_untouched_types(self):
        source = self.store / palette.TRAY
        self.write(source, 'import QtQuick\nIconImage {\n' + palette.OLD_EFFECT + '\n}')
        descriptor = source.with_name('qmldir')
        self.write(descriptor, 'module inir.modules.iris.components\n'
                   'IrisTrayIcon 1.0 IrisTrayIcon.qml\nsingleton Other 1.0 Other.qml\n')
        self.write(source.with_name('Other.qml'), 'pragma Singleton\nimport QtQuick\nQtObject {}')
        self.assertTrue(palette.apply(dict(tray=True)))
        installed = (self.overlay / palette.TRAY).with_name('qmldir')
        self.assertTrue(installed.exists(), 'Qt ignores loose QML files when the store has a qmldir')
        self.assertIn('IrisTrayIcon 1.0 IrisTrayIcon.qml', installed.read_text())
        self.assertIn('singleton Other 1.0 ' + source.with_name('Other.qml').as_uri(), installed.read_text())
        self.assertEqual(installed.read_text(), (self.live / palette.TRAY).with_name('qmldir').read_text())
        self.assertFalse(palette.heal())
        self.write(descriptor, descriptor.read_text() + 'Added 1.0 Added.qml\n')
        self.assertTrue(palette.heal())
        self.assertIn(source.with_name('Added.qml').as_uri(), installed.read_text())

    def test_foreign_qmldir_prevents_a_partial_overlay(self):
        source = self.store / palette.TRAY
        self.write(source, 'import QtQuick\nIconImage {\n' + palette.OLD_EFFECT + '\n}')
        self.write(source.with_name('qmldir'), 'module inir.modules.iris.components\nIrisTrayIcon 1.0 IrisTrayIcon.qml\n')
        manual = (self.overlay / palette.TRAY).with_name('qmldir')
        self.write(manual, 'module inir.modules.iris.components\nIrisTrayIcon 1.0 Custom.qml\n')
        with self.assertRaisesRegex(ValueError, 'qmldir'):
            palette.apply(dict(tray=True))
        self.assertIn('Custom.qml', manual.read_text())
        self.assertFalse((self.overlay / palette.TRAY).exists())
        self.assertFalse(core.config_path().exists())

    @unittest.skipUnless(shutil.which('qml6'), 'Qt 6 QML runtime is optional')
    def test_qt_resolves_patched_store_widget_and_its_original_siblings(self):
        self.write(self.store / 'Widgets/qmldir',
                   'module Widgets\nFace 1.0 Face.qml\nOther 1.0 Other.qml\n')
        for path, number in [(self.store / 'Widgets/Face.qml', 2),
                             (self.live / 'Widgets/Face.qml', 7),
                             (self.store / 'Widgets/Other.qml', 5)]:
            self.write(path, 'import QtQuick\nQtObject { property int number: %d }' % number)
        main = self.directory / 'main.qml'
        self.write(main, '''import QtQuick
import Widgets
QtObject {
    property Face face: Face {}
    property Other other: Other {}
    Component.onCompleted: Qt.exit(face.number * 10 + other.number)
}''')
        env = dict(os.environ, QT_QPA_PLATFORM='offscreen', QML_IMPORT_PATH=os.pathsep.join(
            [str(self.live), str(self.store)]))
        def result():
            return subprocess.run(['qml6', str(main)], env=env, timeout=5, capture_output=True).returncode
        self.assertEqual(result(), 25)
        tray.publish_patches(palette.module_changes('Widgets/Face.qml', ['Widgets/Face.qml']))
        self.assertEqual(result(), 75)

    SHIMA = 'inir/modules/iris/dock/IrisDock.qml'
    SHIMA_SURFACE = 'inir/modules/iris/dock/IrisDockSurface.qml'
    SHIMA_DOCK = '''import QtQuick
Item {
    Item {
        id: launcherGlyph
    }
    SmartAppIcon {
        id: appIcon
        icon: entry.separator ? "" : IrisPieces.appIcon(entry.modelData.appId)
    }
    SmartAppIcon {
        id: largeIcon
        icon: appIcon.icon
        layer.enabled: root.magnify
        layer.smooth: true
        layer.mipmap: true
    }
    SmartAppIcon {
        icon: IrisPieces.appIcon(menu.app?.appId ?? "")
    }
}'''

    def shima(self):
        dock = self.store / self.SHIMA
        self.write(dock, self.SHIMA_DOCK)
        self.write(self.store / self.SHIMA_SURFACE, 'import QtQuick\nItem { IrisDock {} }\n')
        self.write(dock.with_name('qmldir'), 'module inir.modules.iris.dock\n'
                   'IrisDock 1.0 IrisDock.qml\nIrisDockSurface 1.0 IrisDockSurface.qml\n')

    def test_shima_uses_the_local_dock_including_zoom_launcher_and_menu(self):
        self.shima()
        self.assertTrue(palette.available(palette.DOCK), 'Shima does not install the Python dock')
        self.assertTrue(palette.apply(dict(dock=True)))
        self.assertEqual((self.store / self.SHIMA).read_text(), self.SHIMA_DOCK)
        patched = (self.overlay / self.SHIMA).read_text()
        self.assertIn('Iconize.Palette.dockIcon(entry.modelData.appId)', patched)
        self.assertIn('Iconize.Palette.dockIcon(menu.app?.appId ?? "")', patched)
        self.assertEqual(patched.count('layer.effect:'), 4)
        self.assertEqual(patched.count('layer.enabled:'), 4)
        self.assertEqual(patched.count('layer.smooth:'), 4)
        self.assertIn('root.magnify', patched)
        self.assertIn('layer.mipmap: true', patched)
        self.assertIn('IrisDockSurface 1.0 IrisDockSurface.qml', (self.overlay / self.SHIMA).with_name('qmldir').read_text())
        self.assertIn('IrisDock {}', (self.overlay / self.SHIMA_SURFACE).read_text())
        self.assertFalse(palette.heal())
        self.assertFalse(palette.apply(dict(dock=False)))
        self.write(self.store / self.SHIMA, '// update\n' + self.SHIMA_DOCK)
        self.assertTrue(palette.heal())
        self.assertIn('// update', (self.overlay / self.SHIMA).read_text())

    def test_tray_only_resolves_indirect_shima_faces_and_new_preview_scene(self):
        component = (self.store / palette.TRAY).parent
        self.write(self.store / palette.TRAY, 'import QtQuick\nIconImage {\n' + palette.OLD_EFFECT + '\n}')
        self.write(component / 'IrisBubbleFace.qml', 'import QtQuick\nItem { IrisTrayIcon {} }')
        self.write(component / 'IrisTrayStrip.qml', 'import QtQuick\nItem { IrisBubbleFace {} }')
        self.write(component / 'qmldir', 'module inir.modules.iris.components\n'
                   'IrisBubbleFace 1.0 IrisBubbleFace.qml\nIrisTrayStrip 1.0 IrisTrayStrip.qml\n'
                   'IrisTrayIcon 1.0 IrisTrayIcon.qml\n')
        scene = 'inir/modules/iris/preview/scenes/TrayScene.qml'
        self.write(self.store / scene, 'import QtQuick\nItem {\n    IconImage { source: TrayService.getSafeIcon(trayEntry.modelData) }\n}')
        self.assertTrue(palette.apply(dict(tray=True)))
        for name in ('IrisBubbleFace.qml', 'IrisTrayStrip.qml'):
            self.assertTrue((self.overlay / Path(palette.TRAY).parent / name).is_file(), name)
        self.assertNotIn('file://', (self.overlay / palette.TRAY).with_name('qmldir').read_text())
        self.assertIn('IrisTrayIcon {', (self.overlay / scene).read_text())
        self.assertFalse(palette.heal())

    def test_builtin_dock_and_tray_keep_native_effects_when_disabled(self):
        dock = 'shell/modules/dock/DockItem.qml'
        rail = 'shell/modules/bar/framebars/widgets/RailTray.qml'
        self.write(self.base / 'quickshell' / dock, '''import QtQuick
Item {
    Image {
        id: dockIcon
        source: Dock.iconFor(item.className)
        layer.enabled: item.band.style === "seal" && item.count === 0
        layer.effect: MultiEffect {
            saturation: -1
            colorization: 1
            colorizationColor: item.band.silhouette
        }
    }
    SymbolIcon {
        visible: !dockIcon.visible
    }
}''')
        self.write(self.base / 'quickshell' / rail, '''import QtQuick
Item {
    Image {
        source: root.itemSource(cell.modelData)
    }
}''')
        self.assertTrue(palette.apply(dict(tray=True, dock=True)))
        patched = (self.overlay / dock).read_text()
        self.assertIn('item.band.style === "seal" && item.count === 0', patched)
        self.assertEqual(patched.count('layer.enabled:'), 2)
        self.assertEqual(patched.count('layer.effect:'), 2)
        self.assertEqual(patched.count('Iconize.Colorize'), 2)
        self.assertIn('MultiEffect', patched)
        self.assertIn('Iconize.Palette.trayEnabled', (self.overlay / rail).read_text())
        self.assertFalse(palette.heal())

    def test_dock_overrides_only_repair_the_overlay_and_trigger_materialize_once(self):
        self.shima()
        core.save_config({'overrides': {'example': '/tmp/icon.png'}})
        with patch.object(tray, 'backend', return_value='ryoku'), patch.object(tray, '_materialize') as reload:
            self.assertTrue(palette.ensure_dock())
            self.assertTrue((self.overlay / self.SHIMA).is_file())
            self.assertFalse(self.live.exists())
            shutil.copytree(self.overlay, self.live)
            self.assertFalse(palette.ensure_dock())
            self.assertFalse(palette.apply(dict(dock=True), reload=True))
            self.assertTrue(core.load_config()['palette']['dock'])
            reload.assert_called_once_with()
        (self.live / self.SHIMA).unlink()
        self.assertTrue(palette.heal(overlay_only=True))
        self.assertFalse((self.live / self.SHIMA).exists())

    def test_manual_overlay_is_protected_even_when_it_matches_the_live_file(self):
        manual = 'import QtQuick\n// custom user fork\nIconImage {\n' + palette.OLD_EFFECT + '\n}'
        for folder in (self.live, self.overlay):
            self.write(folder / palette.TRAY, manual)
        self.write(self.store / palette.TRAY, manual.replace('custom user fork', 'upstream'))
        with self.assertRaisesRegex(ValueError, 'IrisTrayIcon.qml'):
            palette.apply(dict(tray=True))
        self.assertEqual((self.overlay / palette.TRAY).read_text(), manual)

    @unittest.skipUnless(shutil.which('qs'), 'Quickshell runtime is optional')
    def test_quickshell_dock_lookup_is_reactive_and_independent_of_palette_switch(self):
        self.shima()
        palette.apply({'dock': True, 'colors': ['#000000', '#ffffff']})
        core.save_config({'overrides': {'Fun.Dotify.Beta': '/tmp/My #1.png'},
                          'palette': {'dock': False, 'colors': []}})
        main = self.directory / 'shell.qml'
        self.write(main, '''import QtQuick
import Quickshell
import IconizePalette as Iconize
ShellRoot {
    Timer {
        interval: 100
        running: true
        repeat: true
        onTriggered: {
            if (Iconize.Palette.dockIcon("fun.dotify.beta.desktop") === "file:///tmp/My%20%231.png"
                    && !Iconize.Palette.dockEnabled
                    && Iconize.Palette.colors.length === 2
                    && !Iconize.Palette.dockIcon("unknown")) {
                console.log("DOCK_LOOKUP_OK")
                Qt.quit()
            }
        }
    }
    Timer { interval: 1200; running: true; onTriggered: Qt.quit() }
}''')
        runtime = self.directory / 'runtime'
        runtime.mkdir(mode=0o700)
        env = dict(os.environ, HOME=str(self.directory), QT_QPA_PLATFORM='offscreen',
                   XDG_RUNTIME_DIR=str(runtime), QML_IMPORT_PATH=str(self.live),
                   QML2_IMPORT_PATH=str(self.live), DBUS_SESSION_BUS_ADDRESS='disabled:')
        result = subprocess.run(['qs', '--no-color', '-p', str(main)], env=env, timeout=7,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        self.assertIn('DOCK_LOOKUP_OK', result.stdout)

    def test_native_tray_and_palette_compose_without_masking_user_siblings(self):
        component = (self.store / palette.TRAY).parent
        self.write(component / 'qmldir', 'module inir.modules.iris.components\n'
                   'IrisTrayIcon 1.0 IrisTrayIcon.qml\nIrisBubbleFace 1.0 IrisBubbleFace.qml\n'
                   'IrisImage 1.0 IrisImage.qml\n')
        self.write(self.store / palette.TRAY, 'import QtQuick\nIconImage {\n' + palette.OLD_EFFECT + '\n}')
        self.write(self.store / palette.PANEL,
                   'import QtQuick\nItem { IrisTrayIcon { source: TrayService.getSafeIcon(root.trayItem) } }')
        custom = (self.overlay / palette.PANEL).with_name('IrisImage.qml')
        self.write(custom, '// custom user edit')
        self.write(tray.overlay_path(), tray.BLOCK)
        self.assertTrue(palette.apply(dict(tray=True)))
        panel = (self.overlay / palette.PANEL).read_text()
        self.assertIn('IconizeTray.Tray.iconizeSource(root.trayItem)', panel)
        self.assertEqual(custom.read_text(), '// custom user edit')
        self.assertIn('IrisImage 1.0 IrisImage.qml', custom.with_name('qmldir').read_text())
        self.assertFalse(palette.heal())
        planned = palette._changes({}, include_iris_tray=True)
        for path, text in planned.items():
            self.assertEqual(path.read_text(), text, str(path))
