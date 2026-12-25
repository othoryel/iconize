"""Non-destructive final-pass colour mapping for Ryoku's tray and dock."""
import json
import os
from pathlib import Path
import re

from . import core, tray

PRESETS = {
    'Чёрно-белая': ['#000000', '#FFFFFF'],
    'Графит': ['#25262B', '#A8AFBB', '#F6F7FA'],
    'Сумерки': ['#221E46', '#8A75DB', '#FFD3BD'],
    'Океан': ['#0A2444', '#058F9F', '#A5F1DD', '#F4FFFD'],
}
TRAY = 'inir/modules/iris/components/IrisTrayIcon.qml'
PANEL = 'inir/modules/iris/components/IrisBubbleFace.qml'
PREVIEW = 'inir/modules/iris/preview/IrisGroupPreview.qml'
DOCK = 'shell/modules/bar/barstyles/python/dock/Dock.qml'
SHIMA = 'inir/modules/iris/dock/IrisDock.qml'
SHIMA_SURFACE = 'inir/modules/iris/dock/IrisDockSurface.qml'
TRAY_STRIP = 'inir/modules/iris/components/IrisTrayStrip.qml'
TRAY_SCENE = 'inir/modules/iris/preview/scenes/TrayScene.qml'
DOCK_SCENE = 'inir/modules/iris/preview/scenes/DockScene.qml'
NATIVE_DOCK = 'shell/modules/dock/DockItem.qml'
# Image delegates in Ryoku's built-in styles. Match the app image, leaving
# attention dots, hover plates, window captures and menu actions alone.
TRAY_IMAGES = {
    'shell/modules/bar/framebars/widgets/RailTray.qml': 'source: root.itemSource(cell.modelData)',
    'shell/subshells/kairos/qml/components/TrayFlyout.qml': 'source: flyout.iconSource(trayIcon.modelData)',
    'shell/subshells/orpheus/qml/modules/Tray.qml': 'source: trayItem.modelData.iconPath',
    'shell/subshells/orpheus/qml/cards/TrayCard.qml': 'source: overflowRow.source',
}
DOCK_IMAGES = {
    'shell/modules/dock/DockBand.qml': 'sourceSize.width: Math.round(band.iconSize * 1.3)',
    'shell/modules/bar/popouts/DockPreviewPopout.qml': 'source: root.appIcon',
}
SURFACES = {
    'dock': (SHIMA, NATIVE_DOCK, DOCK, *DOCK_IMAGES),
    'tray': (TRAY, *TRAY_IMAGES),
    'panel': (PANEL,),
}
TARGETS = {
    'dock': ('Док', DOCK),
    'tray': ('Трей', TRAY),
    'panel': ('Виджеты панели', PANEL),
}
IMPORT = 'import IconizePalette as Iconize\n'
DOCK_LAYER = 'layer.enabled: Iconize.Palette.dockEnabled'
OLD_EFFECT = '''    layer.enabled: IrisStyle.light && root.template
    layer.effect: MultiEffect { brightness: -1 }'''
V1_EFFECT = '''    layer.enabled: Iconize.Palette.trayEnabled || (IrisStyle.light && root.template)
    layer.effect: Iconize.Palette.trayEnabled ? iconizeEffect : templateEffect
    Component { id: iconizeEffect; Iconize.Colorize {} }
    Component { id: templateEffect; MultiEffect { brightness: -1 } }'''


# Render the source and the layer at the same resolution. The shader resolves
# each output pixel from 4 x 4 samples after (not before) palette mapping.
LAYER_SIZE = 'Qt.size(Math.ceil(width * 4 * Screen.devicePixelRatio), Math.ceil(height * 4 * Screen.devicePixelRatio))'
NEW_EFFECT = f"""    layer.smooth: true
    layer.textureSize: Iconize.Palette.trayEnabled ? {LAYER_SIZE} : Qt.size(0, 0)
    backer.sourceSize: Iconize.Palette.trayEnabled ? root.layer.textureSize : Qt.size(root.actualSize, root.actualSize)
""" + V1_EFFECT
DOCK_EFFECT = 'layer.effect: Iconize.Colorize {}'


def settings(config):
    value = config.get('palette')
    if not isinstance(value, dict):
        value = {}
    colors = value.get('colors')
    if not isinstance(colors, list) or not 2 <= len(colors) <= 5 or not all(
            isinstance(c, str) and re.fullmatch('#[0-9a-fA-F]{6}', c) for c in colors):
        colors = PRESETS['Чёрно-белая']
    return dict(colors=list(colors), **{k: value.get(k) is True for k in (*TARGETS, 'discrete', 'wallpaper')})


def wallpaper_path():
    return core._xdg('XDG_CACHE_HOME', ('.cache',)) / 'ryoku/colors.json'


def wallpaper_accent():
    """Use the same Material role as the Ryoku wallpaper accent."""
    try:
        data = json.loads(wallpaper_path().read_text(encoding='utf-8'))
    except (OSError, ValueError):
        return None
    primary = data.get('primary') if isinstance(data, dict) else None
    if isinstance(primary, str) and re.fullmatch('#[0-9a-fA-F]{6}', primary):
        return primary.upper()
    return None


def effective_colors(colors, follow, accent):
    """Substitute only for display. The manual first swatch survives toggling."""
    return [accent, *colors[1:]] if follow and accent else list(colors)


def colorize(image, colors, discrete):
    """Match the shader in the GTK preview, preserving source transparency."""
    from PIL import Image, ImageChops, ImageColor
    inks = [ImageColor.getrgb(c) for c in colors]
    rgb = image.convert('RGB')
    grey = rgb.convert('L', (0.2126, 0.7152, 0.0722, 0))
    if discrete and len(inks) == 2:
        # Keep a white glyph distinct from bright saturated backgrounds.
        r, g, b = rgb.split()
        grey = Image.blend(grey, ImageChops.darker(ImageChops.darker(r, g), b), 0.4)
    lut = []
    for i in range(256):
        t = i * (len(inks) - 1) / 255
        if discrete:
            t = int(t + 0.5)
        index = min(int(t), len(inks) - 2)
        lut.extend(round(a + (b - a) * (t - index)) for a, b in zip(inks[index], inks[index+1]))
    grey.putpalette(lut)
    output = grey.convert('RGB')
    output.putalpha(image.getchannel('A'))
    return output


def preview(image, colors, discrete, side):
    """Resolve the palette at the display size, always from the input frame."""
    from PIL import Image
    scale = side / max(image.size)
    size = tuple(max(1, round(d * scale)) for d in image.size)
    # Interpolate low-resolution tray pixmaps before thresholding. Downsampling
    # afterwards keeps the chosen colours solid and antialiases only the edges.
    large = tuple(d * 4 for d in size)
    if image.size != large:
        image = image.resize(large, Image.Resampling.BICUBIC)
    mapped = colorize(image, colors, discrete)
    return mapped.resize(size, Image.Resampling.BOX)


def root():
    return core.config_path().parents[1] / 'quickshell'


def _replace(text, old, new, path):
    if text.count(old) != 1:
        raise ValueError(f'Версия {path.name} не поддерживается')
    return text.replace(old, new, 1)


# The whole foreground is shared by built-in pieces, pinned apps and new
# widget kinds. Keep the plate outside the effect and leave tray images to
# IrisTrayIcon so a reversed palette can never be applied twice.
PANEL_ANCHOR = '        anchors.margins: root.contentInset'
PANEL_LAYER = f"""        layer.enabled: root.iconizePanel && visible && width > 0 && height > 0
        layer.smooth: true
        layer.textureSize: {LAYER_SIZE}
        layer.effect: Iconize.Colorize {{}}"""
PANEL_BINDINGS = """    readonly property bool iconizePanel: Iconize.Palette.panelEnabled
        && root.kind !== "trayApp" && !(root.kind === "tray" && root.trayShowsApps)

    // Feed the shader a grey value at a palette stop. Symbols favour the
    // accent, numbers favour contrast. Dark ink must not disappear on black.
    function iconizeTone(symbol: bool, base: color): color {
        const colors = Iconize.Palette.colors
        const accents = []
        let best = 0, contrast = 0
        for (let i = 0; i < colors.length; ++i) {
            const ratio = ColorUtils.contrastRatio(colors[i], base)
            if (ratio > contrast) { best = i; contrast = ratio }
            if (ratio >= 2.0 && i < colors.length - 1) accents.push(i)
        }
        if (symbol && accents.length > 0) {
            const position = Math.max(0, IrisPieces.extraIds.indexOf(root.kind))
            best = accents[position % accents.length]
        }
        const v = best / Math.max(1, colors.length - 1)
        return Qt.rgba(v, v, v, 1)
    }
    readonly property color iconizeBase: root.bare ? root.backdrop : (IrisStyle.light ? "#ffffff" : "#000000")
    readonly property color iconizeSymbol: root.iconizePanel ? iconizeTone(true, iconizeBase) : root.ink
    readonly property color iconizeNumber: root.iconizePanel ? iconizeTone(false, iconizeBase) : root.ink
    readonly property color iconizeInverse: !root.iconizePanel ? root.ink :
        iconizeTone(false, Iconize.Palette.colors[Math.round(iconizeNumber.r * (Iconize.Palette.colors.length - 1))])
"""
PANEL_EDITS = [
    ('    component Glyph: MaterialSymbol {\n        fill: 1\n        color: root.ink',
     '    component Glyph: MaterialSymbol {\n        fill: 1\n'
     '        property color iconizeOriginal: root.ink\n'
     '        color: !root.iconizePanel ? iconizeOriginal : root.kind === "focus" && Notifications.silent\n'
     '            ? root.iconizeInverse : root.iconizeSymbol'),
    ('    component FaceText: IrisText {\n        color: root.ink',
     '    component FaceText: IrisText {\n'
     '        property color iconizeOriginal: root.ink\n'
     '        color: !root.iconizePanel ? iconizeOriginal : root.kind === "calendar" && !/[0-9]/.test(text)\n'
     '            ? root.iconizeSymbol : root.iconizeNumber'),
    ('color: Notifications.silent ? IrisStyle.identity.indigo : "transparent"',
     'color: Notifications.silent ? (root.iconizePanel ? root.iconizeNumber : IrisStyle.identity.indigo) : "transparent"'),
    ('tint: vitalsFace.state', 'tint: root.iconizePanel ? root.iconizeSymbol : vitalsFace.state'),
]


def _patch_panel(path, text, installed):
    if installed:
        if text.count(PANEL_LAYER) == 1 and text.count(PANEL_BINDINGS) == 1:
            return text
        raise ValueError(f'Неполная интеграция в {path.name}')
    anchor = '    property string kind: ""'
    text = _replace(text, anchor, anchor + '\n' + PANEL_BINDINGS, path)
    # Redirect only direct colour bindings of the two inline components.
    # Their native bindings remain live for an exact reset when disabled.
    def keep_original(match):
        return match[0].replace('\n' + match[1] + '    color:', '\n' + match[1] + '    iconizeOriginal:')

    text = re.sub(r'^( +)(?:Glyph|FaceText) \{\n.*?^\1\}', keep_original, text, flags=re.M | re.S)
    for old, new in PANEL_EDITS:
        text = _replace(text, old, new, path)
    return _replace(text, PANEL_ANCHOR, PANEL_ANCHOR + '\n' + PANEL_LAYER, path)


def _layer(text, anchor, key, *, multiple=False):
    """Add a layer to the item with this binding, never to its background."""
    def insert(match):
        sep = '\n' + match[1]
        return sep.join([match[0], f'layer.enabled: Iconize.Palette.{key}Enabled && visible',
                         'layer.smooth: true', 'layer.textureSize: ' + LAYER_SIZE, DOCK_EFFECT])

    result, count = re.subn(r'^( +)' + re.escape(anchor) + '$', insert, text, flags=re.MULTILINE)
    if count != 1 and not (count > 1 and multiple):
        raise ValueError(f'Не найден элемент Ryoku «{anchor}»')
    return result


def _patch_shima(path, text):
    # All normal, running, menu and preview images bind to the same lookup.
    # The zoomed image inherits the regular image's *source*, not its pixels.
    if path.name == 'IrisDock.qml':
        text = _layer(text, 'id: appIcon', 'dock')
        if 'id: launcherGlyph' in text:
            text = _layer(text, 'id: launcherGlyph', 'dock')
        if 'id: largeIcon' in text:
            # Keep Shima's existing oversampled mipmap when zooming. A second
            # texture or a second layer.enabled binding would break this item.
            old = 'layer.enabled: root.magnify'
            new = '''layer.enabled: root.magnify
                                        layer.effect: Iconize.Palette.dockEnabled ? iconizeZoom : null
                                        Component { id: iconizeZoom; Iconize.Colorize {} }'''
            text = _replace(text, old, new, path)
        menu = 'icon: IrisPieces.appIcon(menu.app?.appId ?? "")'
        if menu in text:
            text = _layer(text, menu, 'dock', multiple=True)
    else:
        text = _layer(text, 'visible: dockIcon.modelData.launcher !== true', 'dock')
        text = _layer(text, 'visible: dockIcon.modelData.launcher === true', 'dock')
    return re.sub(r'IrisPieces\.appIcon\(([^()\n]+)\)',
                  r'(Iconize.Palette.dockIcon(\1) || IrisPieces.appIcon(\1))', text)


def _patch_native_dock(path, text):
    # Ryoku's Seal design already has a silhouette effect. Restore both the
    # condition and the original MultiEffect whenever the palette is off.
    old = 'layer.enabled: item.band.style === "seal" && item.count === 0'
    if old in text:
        text = _replace(text, old, DOCK_LAYER + ' || (' + old.split(': ', 1)[1] + ')', path)
        pattern = r'^( +)layer.effect: (MultiEffect \{[^{}]*\})'
        def select(match):
            sep = '\n' + match[1]
            return sep.join([match[1] + 'layer.smooth: true',
                             'layer.textureSize: Iconize.Palette.dockEnabled ? ' + LAYER_SIZE + ' : Qt.size(0, 0)',
                             'layer.effect: Iconize.Palette.dockEnabled ? iconizeDock : iconizeSeal',
                             'Component { id: iconizeDock; Iconize.Colorize {} }',
                             'Component { id: iconizeSeal; ' + match[2] + ' }'])
        text, count = re.subn(pattern, select, text, flags=re.MULTILINE)
        if count != 1:
            raise ValueError(f'Версия {path.name} не поддерживается')
    else:
        if 'layer.enabled:' in text:
            raise ValueError(f'Неизвестный эффект в {path.name}')
        text = _layer(text, 'id: dockIcon', 'dock')
    text = _layer(text, 'visible: !dockIcon.visible', 'dock')
    return _replace(text, 'source: Dock.iconFor(item.className)',
                    'source: Iconize.Palette.dockSource(item.className) || Dock.iconFor(item.className)', path)


def _patch(path, text=None):
    if text is None:
        text = path.read_text()
    installed = IMPORT in text
    if not installed:
        text = _replace(text, 'import QtQuick\n', 'import QtQuick\n' + IMPORT, path)
    if path.name == 'IrisBubbleFace.qml':
        return _patch_panel(path, text, installed)
    if path.name == 'IrisTrayIcon.qml':
        if installed and text.count(NEW_EFFECT) == 1:
            return text
        return _replace(text, V1_EFFECT if installed else OLD_EFFECT, NEW_EFFECT, path)

    if path.name != 'Dock.qml':
        if installed:
            return text
        if path.name in ('IrisDock.qml', 'DockScene.qml'):
            return _patch_shima(path, text)
        if path.name == 'DockItem.qml':
            return _patch_native_dock(path, text)
        name = str(path.relative_to(root()))
        if name in TRAY_IMAGES:
            text = _layer(text, TRAY_IMAGES[name], 'tray')
            if 'visible: !overflowIcon.visible' in text:
                text = _layer(text, 'visible: !overflowIcon.visible', 'tray')
            return text
        return _layer(text, DOCK_IMAGES[name], 'dock')

    # Upgrade existing layers in place. Never stack a second effect on a layer.
    if installed:
        if text.count(DOCK_LAYER) != 6 or text.count(DOCK_EFFECT) != 6:
            raise ValueError(f'Неполная интеграция в {path.name}')
        if text.count('layer.textureSize: ' + LAYER_SIZE) == 6:
            return text
        old = rf'^ +{re.escape(DOCK_LAYER)}\n +{re.escape(DOCK_EFFECT)}\n'
        text, count = re.subn(old, '', text, flags=re.MULTILINE)
        if count != 6:
            raise ValueError(f'Версия {path.name} не поддерживается')

    # Pinned, running and picker images, plus the glyph fallback for each.
    def insert(match):
        lines = [match[0], DOCK_LAYER, 'layer.smooth: true',
                 'layer.textureSize: ' + LAYER_SIZE, DOCK_EFFECT]
        return ('\n' + match[1]).join(lines)

    for name in ('appIcon', 'runningAppIcon', 'pIcon'):
        # Match only this Image's original binding, before adding the effect.
        size = rf'(^ +id: {name}\n(?:[^{{}}\n]*\n)*? +sourceSize: )Qt\.size\('
        text = re.sub(size, r'\1Iconize.Palette.dockEnabled ? layer.textureSize : Qt.size(',
                      text, count=1, flags=re.MULTILINE)
        for anchor in (f'id: {name}', rf'visible: !?{name}\.(?:source|visible).*'):
            text, count = re.subn(rf'^( +){anchor}$', insert, text, flags=re.MULTILINE)
            if count != 1:
                raise ValueError(f'Версия {path.name} не поддерживается')
    return text


def _overlay_root():
    return root().parent / 'ryoku/user_edits/quickshell'


def _store_root():
    override = os.environ.get('ICONIZE_RYOKU_STORE_QML', '').strip()
    if override:
        return Path(override).expanduser()
    if os.environ.get('ICONIZE_RYOKU_BASE'):
        return Path(os.environ['ICONIZE_RYOKU_BASE']).expanduser() / 'store/qml'
    return core._xdg('XDG_STATE_HOME', ('.local', 'state')) / 'ryoku/store/qml'


def _fresh_sources(name):
    base = os.environ.get('ICONIZE_RYOKU_BASE', '').strip()
    pristine = (Path(base).expanduser() / 'quickshell' if base
                else Path('/usr/share/ryoku/config/quickshell'))
    return [_store_root() / name, pristine / name]


MODULE_MARKER = '# Generated by Iconize from the Ryoku store'


def module_changes(name, local_files):
    """Expose patched types first in QML_IMPORT_PATH without forking a module.

    Qt resolves a named module from a single qmldir. Forward unchanged types
    via the stable store symlink so updates still reach them. Same-directory
    references resolve beside their caller, so callers of patched types must
    also be listed in local_files.
    """
    folder = Path(name).parent
    descriptor = folder / 'qmldir'
    source = _store_root() / descriptor
    if not source.is_file():
        return {}
    overlay = _overlay_root() / descriptor
    if overlay.is_file() and MODULE_MARKER not in overlay.read_text():
        raise ValueError('Уже есть пользовательский qmldir: ' + str(overlay))
    local = {Path(path).name for path in local_files if Path(path).parent == folder}
    # Other user overrides in this module should keep their own bindings.
    local.update(path.name for path in overlay.parent.glob('*.qml') if path.is_file())
    lines = []
    for line in source.read_text().splitlines():
        # Keep versions, singleton/internal declarations and comments intact.
        match = re.match(r'^((?:(?:singleton|internal)\s+)?\w+\s+(?:\d+\.\d+\s+)?)([^\s:]+\.(?:qml|js|mjs))(\s*(?:#.*)?)$', line)
        if match and match[2] not in local:
            uri = (source.parent / match[2]).absolute().as_uri()
            line = match[1] + uri + match[3]
        lines.append(line)
    text = '\n'.join([*lines, MODULE_MARKER, ''])
    return {root() / descriptor: text, overlay: text}


BRIDGE = '// Iconize: local caller of a patched store type\n'


def _source(name):
    for path in (*_fresh_sources(name), root() / name, _overlay_root() / name):
        if path.is_file():
            return path.read_text()
    return None


def available(name):
    for key, (_, primary) in TARGETS.items():
        if name == primary:
            return any(_source(path) is not None for path in SURFACES[key])
    return _source(name) is not None


def _ours(name, text):
    return (IMPORT in text or tray.IRIS_IMPORT in text or text.startswith(BRIDGE)
            or (name == PREVIEW and 'IrisTrayIcon {' in text and 'TrayService.getSafeIcon(trayEntry.modelData)' in text))


def _add_change(changes, name, text):
    overlay = _overlay_root() / name
    if overlay.is_file():
        previous = overlay.read_text()
        if previous != text and not _ours(name, previous):
            raise ValueError('Уже есть пользовательский файл Ryoku: ' + str(overlay))
    changes[root() / name] = text
    changes[overlay] = text


def _publish_module(overlay_only):
    changed = False
    for filename in ('palette.frag.qsb', 'Palette.qml', 'Colorize.qml', 'qmldir'):
        data = (Path(__file__).with_name('effects') / filename).read_bytes()
        name = Path('IconizePalette') / filename
        changed |= core._publish(_overlay_root() / name, data)
        if overlay_only:
            changed |= not (root() / name).is_file() or (root() / name).read_bytes() != data
        else:
            changed |= core._publish(root() / name, data)
    return changed


def _bridge(changes, name):
    """Keep local imports beside the patched type instead of the original."""
    if root() / name in changes:
        return
    source = _source(name)
    if source is not None:
        _add_change(changes, name, BRIDGE + source.removeprefix(BRIDGE))


def _changes(targets, *, include_iris_tray=False):
    changes = {}
    native = include_iris_tray or 'function iconizeSource(' in tray._read(tray.overlay_path())
    for key, names in SURFACES.items():
        for name in names:
            if include_iris_tray and name not in (PANEL, TRAY):
                continue
            # Even a disabled layer with a qmldir remains on the import path.
            # Keep those overlays in sync with their new store versions too.
            installed = _overlay_root() / name
            if not targets.get(key) and not (installed.is_file() and IMPORT in installed.read_text()):
                continue
            source = _source(name)
            if source is not None:
                _add_change(changes, name, _patch(root() / name, source))
    if root() / SHIMA in changes:
        _bridge(changes, SHIMA_SURFACE)
        scene = _source(DOCK_SCENE)
        if scene and 'visible: dockIcon.modelData.launcher !== true' in scene:
            _add_change(changes, DOCK_SCENE, _patch(root() / DOCK_SCENE, scene))
    if root() / TRAY in changes or native:
        _bridge(changes, PANEL)
        for name in (PREVIEW, TRAY_SCENE):
            source = _source(name)
            if not source or 'TrayService.getSafeIcon(trayEntry.modelData)' not in source:
                continue
            if root() / TRAY not in changes:
                _bridge(changes, name)
                continue
            lines = [line.replace('IconImage {', 'IrisTrayIcon {', 1)
                     if 'TrayService.getSafeIcon(trayEntry.modelData)' in line else line
                     for line in source.splitlines(keepends=True)]
            _add_change(changes, name, BRIDGE + ''.join(lines).removeprefix(BRIDGE))
    if root() / PANEL in changes:
        _bridge(changes, TRAY_STRIP)
    if native:
        for name in (PANEL, TRAY_STRIP, PREVIEW, TRAY_SCENE):
            source = changes.get(root() / name, '')
            if 'TrayService.getSafeIcon(' in source:
                _add_change(changes, name, tray.patch_iris(source))
    local = [path.relative_to(root()) for path in changes if path.is_relative_to(root())]
    for name in {path.parent: path for path in local}.values():
        changes.update(module_changes(name, local))
    return changes


def install(targets, *, overlay_only=False):
    """Validate all patches before publishing. Ryoku owns live materialization."""
    changes = _changes(targets)
    if not changes:
        return False
    changed = _publish_module(overlay_only)
    if overlay_only:
        for path in tuple(changes):
            if path.is_relative_to(root()):
                expected = changes.pop(path)
                changed |= not path.is_file() or path.read_text() != expected
    return tray.publish_patches(changes) or changed


def heal(*, overlay_only=False):
    config = core.load_config()
    targets = settings(config)
    targets['dock'] |= bool(config.get('overrides'))
    changed = install(targets, overlay_only=overlay_only)
    # A legacy, inactive module can still import the shared effect.
    if not changed and any(IMPORT in path.read_text() for names in SURFACES.values()
                           for name in names for path in (root() / name, _overlay_root() / name)
                           if path.is_file()):
        return _publish_module(overlay_only)
    return changed


def ensure_dock():
    """Install the reactive dock lookup once when replacing an app icon."""
    if not tray.live_path().is_file() and not os.environ.get('ICONIZE_RYOKU_BASE'):
        return False
    if tray.backend() != 'ryoku' or not available(DOCK):
        return False
    changed = install({'dock': True}, overlay_only=True)
    if changed:
        tray._materialize()
    return changed


def apply(value, *, reload=False):
    config = core.load_config()
    config['palette'] = settings({'palette': value})
    changed = install(config['palette'], overlay_only=reload)
    core.save_config(config)
    if reload and changed:
        tray._materialize()
    return changed
