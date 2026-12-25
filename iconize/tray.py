'''Tray integration that survives shell updates.

Ryoku streams tray updates through shell/services/Tray.qml. Shima also
uses native Quickshell items, so route those image bindings through the
same lookup. Generate both from Ryoku's base and store in user_edits.

Generic path: outside Ryoku the tray list comes from the standard
org.kde.StatusNotifierWatcher. A bare IconName can be replaced through the
user icon theme; pixmap-only and absolute-path items cannot be replaced
from outside the host and are reported as such.
'''
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import socket
import subprocess
import sys
import time
from urllib.parse import unquote, urlsplit

from . import core

BEGIN = '    // Iconize tray begin'
END = '    // Iconize tray end'
HOOK = 'root.iconizeApply('
IRIS_IMPORT = 'import shell.services as IconizeTray // Iconize iris tray\n'
BLOCK = BEGIN + r'''
    property var iconizeConfig: ({})
    property var iconizeRawItems: []
    FileView {
        id: iconizeFile
        path: (Quickshell.env('XDG_CONFIG_HOME') || Quickshell.env('HOME') + '/.config') + '/iconize/config.json'
        watchChanges: true
        printErrors: false
        onFileChanged: reload()
        onLoaded: {
            try { root.iconizeConfig = JSON.parse(text()); }
            catch (e) { console.warn('Iconize: invalid configuration'); return; }
            // After a host disconnect items is empty but the raw frame may
            // be stale; re-applying it would resurrect the old tray.
            if (root.items.length || !root.iconizeRawItems.length)
                root.items = root.iconizeApply(root.iconizeRawItems);
        }
        onLoadFailed: {
            root.iconizeConfig = {};
            if (root.items.length || !root.iconizeRawItems.length)
                root.items = root.iconizeApply(root.iconizeRawItems);
        }
    }

    // A file missing at login may not be watched until the first successful load.
    Timer {
        interval: 2000
        repeat: true
        running: !iconizeFile.loaded
        onTriggered: iconizeFile.reload()
    }

    function iconizeLookup(item) {
        if (!item) return '';
        const cfg = root.iconizeConfig || {};
        const aliases = cfg.tray || {};
        const overrides = cfg.trayIcons ? cfg.trayIcons.overrides || {} : cfg.overrides || {};
        const ids = cfg.trayIcons ? Object.keys(overrides) : Object.keys(aliases);
        const candidates = [item.id, item.title, item.tooltipTitle || (item.tooltip && item.tooltip.title)];
        for (const candidate of candidates) {
            const key = String(candidate || '').trim().split('\n')[0].trim().toLowerCase();
            if (!key) continue;
            const id = ids.find(k => k.toLowerCase() === key) ||
                       ids.find(k => Array.isArray(aliases[k]) &&
                           aliases[k].some(name => String(name).toLowerCase() === key));
            const icon = id && overrides[id];
            if (typeof icon !== 'string' || !icon) continue;
            if (icon.startsWith('/')) return icon.split('/').map(encodeURIComponent).join('/');
            if (icon.startsWith('file:///')) return icon.slice(7);
            return icon;
        }
        return '';
    }

    function iconizeSource(item) {
        // Proxies already carry the replacement. Native items have no service.
        if (!item || item.service) return '';
        const replacement = root.iconizeLookup(item);
        if (!replacement) return '';
        return replacement.startsWith('/') ? 'file://' + replacement : Quickshell.iconPath(replacement, true);
    }

    function iconizeApply(items) {
        root.iconizeRawItems = Array.isArray(items) ? items : [];
        return root.iconizeRawItems.map(function(item) {
            const replacement = root.iconizeLookup(item);
            if (!replacement) return item;
            // Keep the daemon contract: Orpheus and Kairos add file://
            // themselves. Iris's proxy uses iconPath ?? iconName.
            const copy = Object.assign({}, item);
            if (replacement.startsWith('/')) {
                copy.iconPath = replacement;
                copy.iconName = '';
            } else {
                delete copy.iconPath;
                copy.iconName = replacement;
            }
            return copy;
        });
    }
''' + END + '\n'

_SNI_CACHE = (0.0, False)


def _config_root():
    return core.config_path().parents[1]


def live_path():
    return _config_root() / 'quickshell/shell/services/Tray.qml'


def overlay_path():
    return _config_root() / 'ryoku/user_edits/quickshell/shell/services/Tray.qml'


def base_path():
    override = os.environ.get('ICONIZE_RYOKU_BASE', '').strip()
    if override:
        return Path(override).expanduser() / 'quickshell/shell/services/Tray.qml'
    return Path('/usr/share/ryoku/config/quickshell/shell/services/Tray.qml')


def service():
    '''Legacy name: the shared Ryoku tray singleton, not a Shima file.'''
    return live_path()


def socket_path():
    return Path(os.environ.get('XDG_RUNTIME_DIR') or '/tmp') / 'ryoku-shell.sock'


def _read(path):
    try:
        return path.read_text(encoding='utf-8')
    except OSError:
        return ''


def _publish(path, data, mode=0o644):
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.is_file() and path.read_bytes() == data:
        return False
    core._publish(path, data, mode)
    return True


def render_ryoku_tray(text):
    '''Insert the Iconize hook into a pristine shared Tray.qml.'''
    if BEGIN in text:
        if text.count(BEGIN) != 1 or text.count(END) != 1 or HOOK not in text:
            raise ValueError('Повреждена интеграция Iconize в Tray.qml')
        return text
    pattern = r'root\.items\s*=\s*frame\s*&&\s*Array\.isArray\(\s*frame\.items\s*\)\s*\?\s*frame\.items\s*:\s*\[\]\s*;?'
    if len(re.findall(pattern, text)) != 1:
        raise ValueError('Версия Tray.qml не поддерживается')
    if 'import Quickshell.Io' not in text:
        if 'import Quickshell\n' in text:
            text = text.replace('import Quickshell\n', 'import Quickshell\nimport Quickshell.Io\n', 1)
        else:
            imports = list(re.finditer(r'^import .*\n', text, flags=re.MULTILINE))
            if not imports:
                raise ValueError('Версия Tray.qml не поддерживается')
            at = imports[-1].end()
            text = text[:at] + 'import Quickshell.Io\n' + text[at:]
    if '    id: root\n' in text:
        text = text.replace('    id: root\n', '    id: root\n\n' + BLOCK, 1)
    elif 'Singleton {\n' in text:
        text = text.replace('Singleton {\n', 'Singleton {\n' + BLOCK, 1)
    else:
        raise ValueError('Версия Tray.qml не поддерживается')
    text = re.sub(pattern,
                  'root.items = root.iconizeApply(frame && Array.isArray(frame.items) ? frame.items : []);',
                  text, count=1)
    # A host disconnect clears items outside apply(); forget the raw frame
    # too, or the next config reload would resurrect the old tray.
    return re.sub(r'root\.items\s*=\s*\[\]\s*;',
                  'root.iconizeRawItems = []; root.items = [];', text)


def patch_iris(text):
    """IrisStage passes native SystemTray items, bypassing the daemon proxy."""
    if IRIS_IMPORT in text:
        return text
    # Keep the original value as the fallback. No menu, click target, status
    # indicator or item reference is replaced.
    pattern = r'TrayService\.getSafeIcon\(\s*([\w.]+)\s*\)'
    def replace(match):
        return f'(IconizeTray.Tray.iconizeSource({match[1]}) || {match[0]})'
    text, count = re.subn(pattern, replace, text)
    if not count or 'import QtQuick\n' not in text:
        raise ValueError('Не найдена привязка значка в трее Shima')
    return text.replace('import QtQuick\n', 'import QtQuick\n' + IRIS_IMPORT, 1)


def _overlay_changes():
    """Plan all patches before writing anything. Store sources are read-only."""
    from . import palette
    root = _config_root() / 'ryoku/user_edits/quickshell'
    shared = overlay_path()
    if shared.is_symlink() or (shared.exists() and BEGIN not in _read(shared)):
        raise ValueError('В overlay уже есть пользовательский файл: ' + str(shared))
    changes = {shared: render_ryoku_tray(_base_text())}
    # Palette also targets IrisBubbleFace. Compose the two edits once using
    # the current Ryostore sources, including the module's qmldir.
    iris = palette._changes({}, include_iris_tray=True)
    changes.update({path: text for path, text in iris.items() if path.is_relative_to(root)})
    return changes


def _live_matches(changes):
    root = _config_root()
    return all(_read(root / path.relative_to(root / 'ryoku/user_edits')) == text
               for path, text in changes.items())


def _base_text():
    base = base_path()
    if base.is_file():
        return base.read_text(encoding='utf-8')
    live = _read(live_path())
    if live:
        return live
    raise ValueError('Не найден общий трей Ryoku (shell/services/Tray.qml)')


def _gio():
    import gi
    gi.require_version('Gio', '2.0')
    from gi.repository import Gio, GLib
    return Gio, GLib


def _dbus_call(bus, destination, path, interface, method, params=None):
    Gio, GLib = _gio()
    variant = GLib.Variant(params[0], params[1]) if params else None
    result = bus.call_sync(destination, path, interface, method, variant, None,
                           Gio.DBusCallFlags.NONE, 3000, None)
    return result.unpack() if result is not None else None


def _session_bus():
    Gio, _GLib = _gio()
    return Gio.bus_get_sync(Gio.BusType.SESSION, None)


def _sni_available():
    global _SNI_CACHE
    now = time.monotonic()
    if now - _SNI_CACHE[0] < 5:
        return _SNI_CACHE[1]
    try:
        result = _dbus_call(_session_bus(), 'org.freedesktop.DBus', '/org/freedesktop/DBus',
                            'org.freedesktop.DBus', 'NameHasOwner',
                            ('(s)', ('org.kde.StatusNotifierWatcher',)))
        available = bool(result and result[0])
    except Exception:
        available = False
    _SNI_CACHE = (now, available)
    return available


def backend():
    if os.environ.get('ICONIZE_RYOKU_BASE') and base_path().is_file():
        return 'ryoku'
    if socket_path().exists():
        return 'ryoku'
    if _sni_available():
        return 'sni'
    if base_path().is_file() or live_path().is_file():
        return 'ryoku'
    return None


def supported():
    return backend() is not None


def status():
    overlay = overlay_path()
    live = live_path()
    installed = BEGIN in _read(overlay)
    conflict = stale = connected = False
    error = ''
    kind = backend()
    if kind == 'ryoku':
        try:
            changes = _overlay_changes()
            stale = installed and any(_read(path) != text for path, text in changes.items())
            connected = installed and not stale and _live_matches(changes)
        except (OSError, ValueError) as exc:
            stale = installed
            error = str(exc)
            conflict = 'пользовательский' in error
    elif kind == 'sni':
        connected = True
    return {
        'backend': kind,
        'desktop': desktop(),
        'supported': kind is not None,
        'connected': connected,
        'overlay': str(overlay),
        'live': str(live),
        'base': str(base_path()),
        'socket': str(socket_path()),
        'socket_exists': socket_path().exists(),
        'overlay_installed': installed,
        'stale': stale,
        'conflict': conflict,
        'error': error,
    }


def connected():
    return bool(status()['connected'])


def _heal_units():
    from . import palette
    unit_dir = _config_root() / 'systemd/user'
    executable = shutil.which('iconize')
    command = (shlex.quote(executable) + ' tray heal' if executable
               else shlex.quote(sys.executable) + ' -m iconize tray heal')
    service_text = ('[Unit]\nDescription=Iconize tray integration heal\n'
                    'After=graphical-session.target\n'
                    'ConditionPathExists=%t/ryoku-shell.sock\n\n'
                    '[Service]\nType=oneshot\n'
                    'ExecStart=' + command + '\n')
    # Watch every input the overlay is generated from: the Ryoku base, the
    # live materialization, the overlay itself, the store sources (and the
    # store root, so a store swap that adds a surface still triggers), and
    # the shell socket, so a Ryoku restart re-heals even if no file moved.
    watched = [base_path(), live_path(), overlay_path()]
    store = palette._store_root()
    names = {name for group in palette.SURFACES.values() for name in group}
    names.update((palette.PANEL, palette.TRAY_STRIP, palette.PREVIEW,
                  palette.TRAY_SCENE, palette.SHIMA_SURFACE, palette.DOCK_SCENE))
    for name in sorted(names):
        for candidate in (store / name, store / Path(name).parent / 'qmldir'):
            if candidate.is_file() and candidate not in watched:
                watched.append(candidate)
    path_text = ('[Unit]\nDescription=Watch Ryoku tray layer for Iconize\n\n[Path]\n'
                 + ''.join('PathChanged=' + str(path) + '\n' for path in watched)
                 + 'PathChanged=' + str(store) + '\n'
                   'PathChanged=%t/ryoku-shell.sock\n'
                   'Unit=iconize-tray-heal.service\n\n[Install]\nWantedBy=default.target\n')
    changed = _publish(unit_dir / 'iconize-tray-heal.service', service_text.encode())
    changed = _publish(unit_dir / 'iconize-tray-heal.path', path_text.encode()) or changed
    return changed


def _enable_units():
    if os.environ.get('ICONIZE_NO_SYSTEMD'):
        return
    systemctl = shutil.which('systemctl')
    if not systemctl:
        return
    subprocess.run([systemctl, '--user', 'daemon-reload'], check=False,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    subprocess.run([systemctl, '--user', 'enable', '--now', 'iconize-tray-heal.path'],
                   check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def _materialize():
    ryoku = shutil.which('ryoku')
    if not ryoku:
        raise RuntimeError('Команда ryoku не найдена: overlay записан, но не применён')
    result = subprocess.run([ryoku, 'materialize'], check=False,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if result.returncode:
        raise RuntimeError('ryoku materialize не удался: ' + result.stdout.strip())
    shell = shutil.which('ryoku-shell')
    command = [shell, 'reload'] if shell else [ryoku, 'reload']
    result = subprocess.run(command, check=False,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if result.returncode:
        raise RuntimeError('Перезагрузка Ryoku не удалась: ' + result.stdout.strip())


def _install(reload, *, repair_palette=False):
    kind = backend()
    if kind == 'sni':
        return bool(publish_theme_overrides())
    if kind is None:
        raise ValueError('Трей не найден: нет ни Ryoku, ни StatusNotifierWatcher')
    changes = _overlay_changes()
    changed = publish_patches(changes)
    if repair_palette:
        from . import palette
        palette_changed = palette.heal(overlay_only=True) if reload else palette.heal()
        changed |= palette_changed
    units_changed = _heal_units()
    if reload:
        # Enable even when the unit files are unchanged: they may exist
        # but be disabled, which is exactly how the heal silently dies.
        _enable_units()
    if reload and (changed or not _live_matches(changes)):
        _materialize()
        changed = True
    return changed or units_changed


def install(reload=True):
    return _install(reload)


def heal(reload=True):
    return _install(reload, repair_palette=True)


@dataclass(frozen=True)
class TrayApp:
    app_id: str
    name: str
    icon: str
    revision: int = 0
    capability: str = 'unknown'
    icon_name: str = ''


def capability(item):
    icon_name = str(item.get('iconName') or '').strip()
    if icon_name and '/' not in icon_name:
        return 'theme'
    if icon_name.startswith('/') or icon_name.startswith('file://'):
        return 'path'
    if item.get('iconPixmap'):
        return 'pixmap'
    if item.get('iconPath'):
        return 'pixmap'
    return 'unknown'


def _identity(item):
    tooltip = item.get('tooltip')
    hint = item.get('tooltipTitle') or (tooltip.get('title') if isinstance(tooltip, dict) else '')
    return tuple(str(value or '').strip().partition('\n')[0].strip()
                 for value in (item.get('id'), item.get('title'), hint))


def _saved_id(item, config):
    # Keep this order in sync with iconizeLookup in Tray.qml. App ids have
    # priority over titles or aliases shared by two editions of an app.
    aliases = config.get('tray') or {}
    overrides = (config.get('trayIcons') or {}).get('overrides') or {}
    ids = list(dict.fromkeys([*overrides, *aliases]))
    for candidate in _identity(item):
        key = candidate.lower()
        if not key:
            continue
        for app_id in ids:
            if app_id.lower() == key:
                return app_id
        for app_id, names in aliases.items():
            if isinstance(names, list) and any(str(name).lower() == key for name in names):
                return app_id
    return ''


def live_apps(items, config):
    '''Use exactly the path/name from the tray host, including live pixmaps.'''
    result = []
    for item in items:
        if not isinstance(item, dict):
            continue
        identity, title, tooltip = _identity(item)
        service_id = str(item.get('service') or '').strip()
        key = identity or title or tooltip or service_id
        if not key:
            continue
        if (key.startswith('tray-icon tray app ') or
                re.fullmatch(r'chrome_status_icon_\d+', identity) or
                ('/org/ayatana/NotificationItem/' in service_id and
                 re.fullmatch(r'(?=.*[A-Z])(?=.*[a-z])[A-Za-z0-9]{10}', key))):
            title = title or tooltip
            key = title or key
        key = _saved_id(item, config) or key
        icon_name = str(item.get('iconName') or '')
        icon = str(item.get('iconPath') or icon_name or '')
        if icon.startswith('file://'):
            icon = unquote(urlsplit(icon).path)
        revision = 0
        if icon.startswith('/'):
            try:
                revision = os.stat(icon).st_mtime_ns
            except OSError:
                icon = icon_name
        name = title or re.sub(r'_status_icon_\d+$', '', identity) or key
        result.append(TrayApp(key, name, icon, revision,
                              str(item.get('capability') or capability(item)), icon_name))
    return result


def _decode_pixmap(service_id, width, height, data):
    data = bytes(data)
    if width <= 0 or height <= 0 or len(data) < width * height * 4:
        return ''
    rgba = bytearray()
    for at in range(0, width * height * 4, 4):
        alpha, red, green, blue = data[at:at + 4]
        rgba.extend((red, green, blue, alpha))
    from PIL import Image
    digest = hashlib.sha256(service_id.encode() + data).hexdigest()[:32]
    path = core.cache_dir().parent / 'tray-pixmaps' / (digest + '.png')
    if not path.is_file():
        path.parent.mkdir(parents=True, exist_ok=True)
        Image.frombytes('RGBA', (width, height), bytes(rgba)).save(path)
    return str(path)


def _sni_item(service_id, props):
    def value(key, default=''):
        item = props.get(key, default)
        return item.unpack() if hasattr(item, 'unpack') else item
    icon_name = str(value('IconName') or '')
    theme_path = str(value('IconThemePath') or '')
    tooltip = value('ToolTip')
    pixmaps = value('IconPixmap', []) or []
    pixmap_path = ''
    if pixmaps:
        width, height, data = max(pixmaps, key=lambda p: int(p[0]) * int(p[1]))
        pixmap_path = _decode_pixmap(service_id, int(width), int(height), data)
    icon_path = pixmap_path
    if not icon_path and icon_name.startswith('file://'):
        icon_path = unquote(urlsplit(icon_name).path)
    elif not icon_path and icon_name.startswith('/'):
        icon_path = icon_name
    elif not icon_path and icon_name and theme_path:
        direct = Path(theme_path) / (icon_name + '.png')
        if direct.is_file():
            icon_path = str(direct)
        else:
            found = sorted(Path(theme_path).glob('*/apps/' + icon_name + '.png'))
            icon_path = str(found[0]) if found else ''
    item = {
        'id': str(value('Id') or ''),
        'title': str(value('Title') or ''),
        'tooltipTitle': str(tooltip[2] or '') if isinstance(tooltip, (list, tuple)) and len(tooltip) > 2 else '',
        'iconName': icon_name,
        'iconThemePath': theme_path,
        'iconPath': icon_path,
        'iconPixmap': bool(pixmap_path),
        'status': str(value('Status') or ''),
        'category': str(value('Category') or ''),
        'service': service_id,
    }
    item['capability'] = capability(item)
    return item


def sni_items():
    bus = _session_bus()
    result = _dbus_call(bus, 'org.kde.StatusNotifierWatcher', '/StatusNotifierWatcher',
                        'org.freedesktop.DBus.Properties', 'Get',
                        ('(ss)', ('org.kde.StatusNotifierWatcher',
                                  'RegisteredStatusNotifierItems')))
    services = list(result[0]) if result else []
    items = []
    for service_id in services:
        bus_name, _, rest = str(service_id).partition('/')
        if not bus_name or not rest:
            continue
        try:
            props = _dbus_call(bus, bus_name, '/' + rest,
                               'org.freedesktop.DBus.Properties', 'GetAll',
                               ('(s)', ('org.kde.StatusNotifierItem',)))[0]
        except Exception:
            continue
        items.append(_sni_item(str(service_id), props))
    return items


def _override_for(item, config):
    return core.tray_settings(config)['overrides'].get(_saved_id(item, config), '')


def _managed_theme_paths(icons_root, icon_name):
    return {(icons_root / 'hicolor' / (str(size) + 'x' + str(size)) / 'apps' / (icon_name + '.png')).resolve()
            for size in (16, 22, 24, 32, 48, 64, 128, 256)}


def _theme_source(item, icon_name, icons_root):
    # Find the host original theme icon, never our published copy.
    candidates = []
    icon_path = str(item.get('iconPath') or '')
    if icon_path.startswith('file://'):
        icon_path = unquote(urlsplit(icon_path).path)
    if icon_path:
        candidates.append(Path(icon_path))
    theme_path = str(item.get('iconThemePath') or '')
    if theme_path:
        root = Path(theme_path)
        for suffix in ('.png', '.svg'):
            candidates.append(root / (icon_name + suffix))
            candidates.extend(sorted(root.glob('*/apps/' + icon_name + suffix)))
            candidates.extend(sorted(root.glob('*/status/' + icon_name + suffix)))
    managed = _managed_theme_paths(icons_root, icon_name)
    for candidate in candidates:
        try:
            resolved = candidate.expanduser().resolve()
        except OSError:
            continue
        if resolved.is_file() and resolved not in managed:
            return resolved
    roots = [icons_root, Path.home() / '.icons', Path('/usr/share/icons'), Path('/usr/share/pixmaps')]
    found = []
    for root in roots:
        if not root.is_dir():
            continue
        for suffix in ('.svg', '.png'):
            for candidate in root.rglob(icon_name + suffix):
                try:
                    resolved = candidate.resolve()
                except OSError:
                    continue
                if resolved.is_file() and resolved not in managed:
                    found.append(resolved)
    if not found:
        return None
    def rank(path):
        parts = {part.lower() for part in path.parts}
        size = path.stat().st_size if path.exists() else 0
        return (bool(parts & {'status', 'panel', 'tray'}), path.suffix.lower() == '.svg', size)
    return max(found, key=rank)


def _tray_frame(source):
    from PIL import Image
    if Path(source).suffix.lower() == '.svg':
        return core.icon_frame(source)
    with Image.open(source) as image:
        return image.convert('RGBA')


def _square(image, size):
    from PIL import Image
    if image.size == (size, size):
        return image
    canvas = Image.new('RGBA', (size, size))
    canvas.alpha_composite(image, ((size - image.width) // 2, (size - image.height) // 2))
    return canvas


def publish_theme_overrides(items=None, update_cache=True):
    # Outside Ryoku a host using a bare IconName resolves it through the
    # icon theme, so publishing under that name both replaces and recolours
    # the tray icon without depending on the shell. Pixmap/path items are
    # drawn by the host itself and cannot be intercepted this way.
    if items is None:
        items = sni_items()
    config = core.load_config()
    icons_root = core._xdg('XDG_DATA_HOME', ('.local', 'share')) / 'icons'
    desired = {}
    from io import BytesIO
    from PIL import Image
    from . import palette
    style = palette.settings(config)
    recolor = bool(style['tray'])
    colors = palette.effective_colors(style['colors'], style['wallpaper'], palette.wallpaper_accent()) if recolor else []
    for item in items:
        if capability(item) != 'theme':
            continue
        icon_name = str(item.get('iconName') or '')
        if not re.fullmatch(r'[A-Za-z0-9._+-]+', icon_name):
            continue
        override = _override_for(item, config)
        source = None
        if override and Path(override).expanduser().is_file():
            source = Path(override).expanduser()
        elif override and '/' not in override:
            source = _theme_source({}, override, icons_root)
        if source is None and recolor:
            source = _theme_source(item, icon_name, icons_root)
        if source is None:
            continue
        frame = _tray_frame(source)
        for size in (16, 22, 24, 32, 48, 64, 128, 256):
            rendered = palette.preview(frame, colors, style['discrete'], size) if recolor else frame.resize((size, size), Image.Resampling.LANCZOS)
            buffer = BytesIO()
            _square(rendered, size).save(buffer, 'PNG')
            path = icons_root / 'hicolor' / (str(size) + 'x' + str(size)) / 'apps' / (icon_name + '.png')
            desired[path] = buffer.getvalue()
    manifest = core.data_dir() / 'theme-overrides.json'
    try:
        old = json.loads(manifest.read_text(encoding='utf-8'))
    except (OSError, ValueError):
        old = []
    for raw in old if isinstance(old, list) else []:
        path = Path(str(raw))
        if path not in desired and icons_root in path.parents:
            try:
                path.unlink()
            except OSError:
                pass
    for path, data in desired.items():
        _publish(path, data)
    _publish(manifest, json.dumps(sorted(str(p) for p in desired)).encode(), 0o600)
    if update_cache:
        cache = shutil.which('gtk-update-icon-cache') or shutil.which('gtk4-update-icon-cache')
        if cache:
            subprocess.run([cache, '-f', '-t', str(icons_root / 'hicolor')], check=False,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return sorted(desired)


def _read_socket_frame(timeout=3):
    with socket.socket(socket.AF_UNIX) as sock:
        sock.settimeout(timeout)
        sock.connect(str(socket_path()))
        sock.sendall(b'subscribe tray\n')
        data = bytearray()
        while b'\n' not in data:
            chunk = sock.recv(65536)
            if not chunk:
                raise ConnectionError('Ryoku tray socket closed')
            data.extend(chunk)
            if len(data) > 16 * 1024 * 1024:
                raise ValueError('Oversized tray frame')
    frame = json.loads(bytes(data).split(b'\n')[0])
    items = frame.get('items') if isinstance(frame, dict) else None
    if not isinstance(items, list):
        raise ValueError('Invalid tray frame')
    return items


def current_items():
    if socket_path().exists():
        try:
            return _read_socket_frame()
        except (OSError, ValueError):
            pass
    return sni_items()


def _subscribe_socket(stop, callback):
    with socket.socket(socket.AF_UNIX) as sock:
        sock.settimeout(1)
        sock.connect(str(socket_path()))
        sock.sendall(b'subscribe tray\n')
        data = bytearray()
        while not stop.is_set():
            try:
                chunk = sock.recv(65536)
            except socket.timeout:
                continue
            if not chunk:
                raise ConnectionError('Ryoku tray socket closed')
            data.extend(chunk)
            if len(data) > 16 * 1024 * 1024:
                raise ValueError('Oversized tray frame')
            if b'\n' in data:
                *frames, data = data.split(b'\n')
                frame = json.loads(frames[-1])
                items = frame.get('items') if isinstance(frame, dict) else None
                if not isinstance(items, list):
                    raise ValueError('Invalid tray frame')
                callback(items)


def subscribe(stop, callback):
    '''Follow tray snapshots; Ryoku socket first, generic SNI as fallback.'''
    while not stop.is_set():
        if socket_path().exists():
            try:
                _subscribe_socket(stop, callback)
                continue
            except (OSError, ValueError):
                if stop.is_set():
                    return
        try:
            callback(sni_items())
        except Exception:
            callback(None)
        stop.wait(2)


def _overlay_mirror(path):
    config = _config_root()
    try:
        relative = path.relative_to(config / 'quickshell')
    except ValueError:
        return None
    return config / 'ryoku/user_edits/quickshell' / relative


def publish_patches(changes):
    '''Validate edits, mirror quickshell files into the overlay, publish.'''
    expanded = dict(changes)
    for path, text in list(changes.items()):
        mirror = _overlay_mirror(path)
        if mirror is None or mirror in expanded:
            continue
        if mirror.is_file() and mirror.read_text(encoding='utf-8') != path.read_text(encoding='utf-8'):
            raise ValueError('Overlay уже отличается от live-файла: ' + str(mirror))
        expanded[mirror] = text
    pending = []
    for path, text in expanded.items():
        if path.is_symlink():
            raise ValueError('Нельзя заменить ссылку ' + path.name)
        old = path.read_bytes() if path.is_file() else None
        if old != text.encode():
            mode = path.stat().st_mode & 0o777 if path.is_file() else 0o644
            pending.append((path, old, text.encode(), mode))
    for path, old, _new, _mode in pending:
        if old is None or 'user_edits' in path.parts:
            continue
        backup = path.with_suffix('.qml.before-iconize')
        if not backup.exists():
            shutil.copy2(path, backup)
    written = []
    try:
        for path, old, new, mode in pending:
            current = path.read_bytes() if path.is_file() else None
            if current != old:
                raise ValueError('Файл ' + path.name + ' изменился. Повторите применение')
            _publish(path, new, mode)
            written.append((path, old, mode))
    except Exception:
        for path, old, mode in reversed(written):
            if old is None:
                try:
                    path.unlink()
                except OSError:
                    pass
            else:
                _publish(path, old, mode)
        raise
    return bool(written)


def aliases(app_id, name):
    values = {app_id, name, app_id.removesuffix('.desktop')}
    if app_id.startswith(('org.', 'com.', 'io.', 'net.')):
        values.add(app_id.removesuffix('.desktop').split('.')[-1])
    return sorted({v.strip().lower() for v in values if v.strip()})


def desktop(env=None):
    env = os.environ if env is None else env
    names = [env.get(key, '') for key in ('XDG_CURRENT_DESKTOP', 'XDG_SESSION_DESKTOP', 'DESKTOP_SESSION')]
    for part in ':'.join(names).lower().split(':'):
        for name in ('KDE', 'GNOME', 'Xfce', 'Cinnamon', 'MATE', 'LXQt', 'Hyprland', 'Sway', 'Niri', 'Ryoku'):
            if name.lower() in part or (name == 'KDE' and 'plasma' in part):
                return name
    if env.get('HYPRLAND_INSTANCE_SIGNATURE'):
        return 'Hyprland'
    return next((name for name in names if name), 'Linux')
