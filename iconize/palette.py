"""Non-destructive final-pass colour mapping for Ryoku's tray and dock."""
import json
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
TARGETS = {
    'dock': ('Док', DOCK),
    'tray': ('Трей', TRAY),
    'panel': ('Виджеты Iris', PANEL),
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


def _patch(path):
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


def install(targets):
    changes = {}
    for key, (_, name) in TARGETS.items():
        if targets.get(key):
            path = root() / name
            changes[path] = _patch(path)
    if not changes:
        return False
    preview = root() / PREVIEW
    if targets.get('tray') and preview.is_file():
        source = preview.read_text()
        lines = [line.replace('IconImage {', 'IrisTrayIcon {', 1)
                 if 'TrayService.getSafeIcon(trayEntry.modelData)' in line else line
                 for line in source.splitlines(keepends=True)]
        changes[preview] = ''.join(lines)
    changed = False
    for filename in ('palette.frag.qsb', 'Palette.qml', 'Colorize.qml', 'qmldir'):
        source = Path(__file__).with_name('effects') / filename
        changed |= core._publish(root() / 'IconizePalette' / filename, source.read_bytes())
    return tray.publish_patches(changes) or changed


def apply(value):
    config = core.load_config()
    config['palette'] = settings({'palette': value})
    changed = install(config['palette'])
    core.save_config(config)
    return changed
