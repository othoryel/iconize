import os
from pathlib import Path
import tempfile
import threading
import unittest
from unittest.mock import patch

from PIL import Image

from iconize import core, palette, tray


class PaletteTest(unittest.TestCase):
    def setUp(self):
        # Never let a test regenerate from this machine's live Ryoku
        # store/pristine tree; tests that need a store set it explicitly.
        env = patch.dict(os.environ, {
            'ICONIZE_RYOKU_STORE_QML': '/nonexistent-iconize-store',
            'ICONIZE_RYOKU_BASE': '/nonexistent-iconize-base',
        })
        env.start()
        self.addCleanup(env.stop)

    def test_from_luminance_with_alpha(self):
        image = Image.new('RGBA', (4, 1))
        image.putdata([(0, 0, 0, 64), (255, 255, 255, 255), (255, 0, 0, 120), (0, 255, 0, 0)])
        result = palette.colorize(image, ['#000000', '#ffffff'], False)
        self.assertEqual(list(result.getpixel((x, 0)) for x in range(4)), [
            (0, 0, 0, 64), (255, 255, 255, 255), (54, 54, 54, 120), (182, 182, 182, 0)])
        self.assertEqual(image.getpixel((2, 0)), (255, 0, 0, 120))

    def test_discrete_colors_reversed(self):
        image = Image.new('RGBA', (256, 1))
        image.putdata([(x, x, x, 255) for x in range(256)])
        colors = ['#FFFFFF', '#AA5588', '#000000']
        result = palette.colorize(image, colors, True)
        self.assertEqual({rgb for count, rgb in result.getcolors()}, {
            (255, 255, 255, 255), (170, 85, 136, 255), (0, 0, 0, 255)})
        self.assertEqual(result.getpixel((0, 0)), (255, 255, 255, 255))

    def test_preview_uses_fresh_pixels_after_palette_cycles(self):
        image = Image.new('RGBA', (16, 16), (39, 160, 248, 255))
        for x in range(16):
            for y in range(x):
                image.putpixel((x, y), (255, 255, 255, 255))
        original = image.tobytes()
        colors = ['#FFFFFF', '#000000']
        first = palette.preview(image, colors, True, 28)
        self.assertEqual(first.getpixel((0, 27)), (255, 255, 255, 255))
        self.assertEqual(first.getpixel((27, 0)), (0, 0, 0, 255))
        self.assertTrue(any(0 < rgba[0] < 255 for _, rgba in first.getcolors()))
        for _ in range(4):
            for preset in palette.PRESETS.values():
                palette.preview(image, preset, False, 28)
        self.assertEqual(image.tobytes(), original)
        self.assertEqual(first.tobytes(), palette.preview(image, colors, True, 28).tobytes())

    def test_preview_maintains_transparent_margin(self):
        image = Image.new('RGBA', (64, 32), (0, 0, 0, 0))
        image.paste((255, 255, 255, 255), (10, 0, 48, 32))
        result = palette.preview(image, ['#000000', '#FFFFFF'], True, 16)
        self.assertEqual(result.size, (16, 8))
        self.assertEqual(result.getpixel((0, 0))[3], 0)
        self.assertEqual(result.getpixel((2, 0)), (255, 255, 255, 128))
        self.assertEqual(result.getpixel((3, 0)), (255, 255, 255, 255))

    def test_upgrade_v1_layers_without_stacking(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {'XDG_CONFIG_HOME': tmp}):
            dock = palette.root() / palette.DOCK
            dock.parent.mkdir(parents=True)
            layer = f'  {palette.DOCK_LAYER}\n  {palette.DOCK_EFFECT}\n'
            dock.write_text('import QtQuick\n' + palette.IMPORT + 'Item {\n' + ''.join(
                f' Image {{\n  id: {key}\n{layer}  sourceSize: Qt.size(32, 32)\n }}\n'
                f' Text {{\n  visible: !{key}.visible\n{layer} }}\n'
                for key in ('appIcon', 'runningAppIcon', 'pIcon')) + '}\n')
            iris = palette.root() / palette.TRAY
            iris.parent.mkdir(parents=True)
            iris.write_text('import QtQuick\n' + palette.IMPORT + 'IconImage {\n' + palette.V1_EFFECT + '\n}')
            targets = dict(tray=True, dock=True)
            self.assertTrue(palette.install(targets))
            self.assertFalse(palette.install(targets))
            self.assertEqual(dock.read_text().count(palette.DOCK_EFFECT), 6)
            self.assertEqual(dock.read_text().count('layer.smooth: true'), 6)
            self.assertEqual(dock.read_text().count('layer.textureSize : Qt.size(32, 32)'), 3)
            self.assertEqual(iris.read_text().count('backer.sourceSize:'), 1)
            self.assertEqual(iris.read_text().count(palette.V1_EFFECT), 1)

    def test_default_and_validation(self):
        self.assertEqual(palette.settings({}), dict(dock=False, tray=False, panel=False, discrete=False, wallpaper=False,
                                                     colors=['#000000', '#FFFFFF']))
        value = palette.settings({'palette': {'colors': ['?', 'blue'], 'tray': True, 'dock': 'false'}})
        self.assertEqual(value['colors'], palette.PRESETS['Чёрно-белая'])
        self.assertTrue(value['tray'])
        self.assertFalse(value['dock'])

    def test_wallpaper_changes_only_the_displayed_accent(self):
        manual = ['#DC8ADD', '#CFC7EE', '#FFFFFF']
        config = {'palette': {'colors': manual, 'wallpaper': True, 'panel': True}}
        style = palette.settings(config)
        self.assertTrue(style['wallpaper'])
        for accent in ['#E3B7F4', '#FC1234', '#223344']:
            result = palette.effective_colors(style['colors'], style['wallpaper'], accent)
            self.assertEqual(result, [accent, '#CFC7EE', '#FFFFFF'])
        self.assertEqual(palette.effective_colors(style['colors'], False, '#010203'), manual)
        self.assertEqual(palette.effective_colors(style['colors'], True, None), manual)
        self.assertEqual(style['colors'][0], '#DC8ADD')
        self.assertFalse(palette.settings({'palette': {'wallpaper': 'false'}})['wallpaper'])

    def test_ryoku_wallpaper_role_fallback_and_recovery(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {'XDG_CACHE_HOME': tmp}):
            path = Path(tmp) / 'ryoku/colors.json'
            self.assertEqual(palette.wallpaper_path(), path)
            self.assertIsNone(palette.wallpaper_accent())
            for data in (b'{', b'[]', b'{"primary":false}', b'{"primary":"#AAA"}',
                         b'{"primary":"#12345g"}', b'{"secondary":"#112233"}', b'\xff'):
                core._publish(path, data)
                self.assertIsNone(palette.wallpaper_accent())
            core._publish(path, b'{"primary":"#aaBB99"}')
            self.assertEqual(palette.wallpaper_accent(), '#AABB99')
            core._publish(path, b'{"primary":"#fafafe"}')
            self.assertEqual(palette.wallpaper_accent(), '#FAFAFE')

    def test_wallpaper_does_not_replace_manual_swatches_on_disk(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {
                'XDG_CACHE_HOME': tmp, 'XDG_CONFIG_HOME': tmp}):
            core._publish(palette.wallpaper_path(), b'{"primary":"#A7A7FF"}')
            colors = ['#333333', '#EEEEEE']
            palette.apply(dict(colors=colors, wallpaper=True))
            saved = core.load_config()['palette']
            self.assertTrue(saved['wallpaper'])
            self.assertEqual(saved['colors'], colors)
            palette.apply(dict(saved, wallpaper=False))
            self.assertEqual(core.load_config()['palette']['colors'], colors)

    def test_idempotent_install_and_disable(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {'XDG_CONFIG_HOME': tmp}):
            dock = palette.root() / palette.DOCK
            dock.parent.mkdir(parents=True)
            original = 'import QtQuick\nItem {\n' + ''.join(
                f' Image {{\n  id: {key}\n }}\n Text {{\n  visible: !{key}.visible\n }}\n'
                for key in ('appIcon', 'runningAppIcon', 'pIcon')) + '}\n'
            dock.write_text(original)
            iris = palette.root() / palette.TRAY
            iris.parent.mkdir(parents=True)
            iris.write_text('import QtQuick\nIconImage {\n' + palette.OLD_EFFECT + '\n}')
            core.save_config({'overrides': {'steam': 'steam-new'}, 'tray': {}, 'sources': {'steam': 'steam'}})
            self.assertTrue(palette.apply(dict(dock=True, tray=True)))
            self.assertFalse(palette.apply(dict(dock=True, tray=True)))
            self.assertTrue((palette.root() / 'IconizePalette/palette.frag.qsb').is_file())
            self.assertEqual(dock.read_text().count(palette.DOCK_LAYER), 6)
            self.assertEqual(dock.with_suffix('.qml.before-iconize').read_text(), original)
            self.assertIn('templateEffect', iris.read_text())
            self.assertFalse(palette.apply(dict(tray=False, dock=False)))
            cfg = core.load_config()
            self.assertFalse(cfg['palette']['dock'])
            self.assertEqual(cfg['overrides'], {'steam': 'steam-new'})
            self.assertEqual(cfg['sources'], {'steam': 'steam'})

    def test_panel_covers_future_widgets_without_a_second_tray_effect(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {'XDG_CONFIG_HOME': tmp}):
            panel = palette.root() / palette.PANEL
            panel.parent.mkdir(parents=True)
            original = ('import QtQuick\nItem {\n    property string kind: ""\n' +
                        '\n'.join(before for before, after in palette.PANEL_EDITS) +
                        '\n    Item {\n' + palette.PANEL_ANCHOR +
                        '\n        Glyph {\n            color: "red"\n        }\n'
                        '        Loader { source: "NewWidget.qml" }\n    }\n}\n')
            panel.write_text(original)
            self.assertTrue(palette.apply(dict(panel=True)))
            patched = panel.read_text()
            self.assertEqual(patched.count(palette.PANEL_LAYER), 1)
            self.assertIn('iconizeOriginal: "red"', patched)
            self.assertIn('root.kind !== "trayApp"', patched)
            self.assertLess(patched.index(palette.PANEL_LAYER), patched.index('NewWidget.qml'))
            self.assertFalse(palette.apply(dict(panel=True, colors=['#FFFFFF', '#613583'])))
            self.assertEqual(panel.read_text(), patched)
            cfg = core.load_config()['palette']
            self.assertTrue(cfg['panel'])
            self.assertFalse(cfg['tray'] or cfg['dock'])
            self.assertFalse(palette.apply(dict(panel=False)))
            self.assertEqual(panel.with_suffix('.qml.before-iconize').read_text(), original)

    def test_incompatible_panel_keeps_existing_settings(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {'XDG_CONFIG_HOME': tmp}):
            panel = palette.root() / palette.PANEL
            panel.parent.mkdir(parents=True)
            original = 'import QtQuick\nItem {}\n'
            panel.write_text(original)
            core.save_config({'overrides': {}, 'palette': {'tray': True}})
            before = core.config_path().read_bytes()
            with self.assertRaises(ValueError):
                palette.apply(dict(panel=True))
            self.assertEqual(core.config_path().read_bytes(), before)
            self.assertEqual(panel.read_text(), original)

    def test_unsupported_version_leaves_both_targets_untouched(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {'XDG_CONFIG_HOME': tmp}):
            iris, dock = (palette.root()/p for p in (palette.TRAY, palette.DOCK))
            for path in (iris, dock):
                path.parent.mkdir(parents=True)
                path.write_text('import QtQuick\n' + palette.OLD_EFFECT)
            with self.assertRaises(ValueError):
                palette.apply({'dock': True, 'tray': True})
            self.assertEqual(iris.read_text(), dock.read_text())
            self.assertFalse(core.config_path().exists())

    def test_heal_restores_palette_module_to_overlay(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {'XDG_CONFIG_HOME': tmp}):
            dock = palette.root() / palette.DOCK
            dock.parent.mkdir(parents=True)
            dock.write_text('import QtQuick\n' + palette.IMPORT + 'Item {}\n')
            self.assertTrue(palette.heal())
            overlay_module = Path(tmp) / 'ryoku/user_edits/quickshell/IconizePalette'
            for name in ('palette.frag.qsb', 'Palette.qml', 'Colorize.qml', 'qmldir'):
                self.assertTrue((overlay_module / name).is_file(), name)
                self.assertTrue((palette.root() / 'IconizePalette' / name).is_file(), name)
            self.assertFalse(palette.heal())

    def test_tray_palette_generates_overlay_from_store_source(self):
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp) / 'config'
            store = Path(tmp) / 'store'
            source = store / 'inir/modules/iris/components/IrisTrayIcon.qml'
            source.parent.mkdir(parents=True)
            source.write_text('import QtQuick\nIconImage {\n' + palette.OLD_EFFECT + '\n}')
            with patch.dict(os.environ, {'XDG_CONFIG_HOME': str(config),
                                         'ICONIZE_RYOKU_STORE_QML': str(store)}):
                self.assertTrue(palette.apply(dict(tray=True)))
                live = palette.root() / palette.TRAY
                overlay = config / 'ryoku/user_edits/quickshell' / palette.TRAY
                self.assertIn(palette.IMPORT, live.read_text())
                self.assertEqual(live.read_text(), overlay.read_text())
                self.assertFalse(palette.apply(dict(tray=True)))

    def test_tray_palette_regenerates_from_updated_store_source(self):
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp) / 'config'
            store = Path(tmp) / 'store'
            source = store / 'inir/modules/iris/components/IrisTrayIcon.qml'
            source.parent.mkdir(parents=True)
            source.write_text('import QtQuick\nIconImage {\n' + palette.OLD_EFFECT + '\n}')
            with patch.dict(os.environ, {'XDG_CONFIG_HOME': str(config),
                                         'ICONIZE_RYOKU_STORE_QML': str(store)}):
                self.assertTrue(palette.apply(dict(tray=True)))
                source.write_text('import QtQuick\n// upstream v2\nIconImage {\n' + palette.OLD_EFFECT + '\n}')
                self.assertTrue(palette.heal())
                live = palette.root() / palette.TRAY
                overlay = config / 'ryoku/user_edits/quickshell' / palette.TRAY
                self.assertIn('// upstream v2', live.read_text())
                self.assertEqual(live.read_text(), overlay.read_text())
                self.assertEqual(live.read_text().count(palette.IMPORT), 1)
                self.assertFalse(palette.heal())


class LiveTrayTest(unittest.TestCase):
    def test_real_pixmap_theme_and_independent_overrides(self):
        with tempfile.TemporaryDirectory() as tmp:
            icon = Path(tmp)/'tray pixmap.png'
            icon.touch()
            apps = tray.live_apps([
                {'id': 'chat', 'title': 'Chat', 'iconPath': str(icon), 'iconName': 'wrong'},
                {'id': 'app', 'iconName': 'app-symbolic', 'iconPath': ''},
                {'id': 'test', 'iconPath': icon.as_uri()},
                {'id': 'chrome_status_icon_1', 'tooltip': {'title': 'Notes'}, 'iconName': 'notes'},
            ], {'overrides': {'chat': 'desktop-icon'}})
            self.assertEqual([a.icon for a in apps], [str(icon), 'app-symbolic', str(icon), 'notes'])
            self.assertEqual(apps[-1].app_id, 'Notes')
            self.assertEqual(apps[-1].name, 'Notes')
            self.assertEqual(tray.live_apps([], {}), [])

    def test_existing_mapping_after_app_restart(self):
        cfg = {'tray': {'com.example.App': ['com.example.app', 'app']}}
        apps = tray.live_apps([{'id': 'random', 'title': 'App', 'iconName': 'app-live'}], cfg)
        self.assertEqual(apps[0].app_id, 'com.example.App')
        self.assertEqual(apps[0].icon, 'app-live')

    def test_subscription_handles_split_frames_and_removals(self):
        stop, received = threading.Event(), []
        def deliver(items):
            received.append(items)
            if len(received) == 2:
                stop.set()
        with patch.object(tray.socket, 'socket') as factory:
            socket = factory.return_value.__enter__.return_value
            socket.recv.side_effect = [b'{"items":[{"id":"ch', b'at"}]}\n', b'{"items":[]}\n']
            tray.subscribe(stop, deliver)
            socket.sendall.assert_called_once_with(b'subscribe tray\n')
        self.assertEqual(received, [[{'id': 'chat'}], []])
