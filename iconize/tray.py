"""Optional Ryoku Iris integration. Keep normal tray icons for unselected apps."""
from dataclasses import dataclass
import json
import os
import re
import shutil
import socket
from urllib.parse import unquote, urlsplit

from . import core

BEGIN = '    // Iconize tray begin'
END = '    // Iconize tray end'
ANCHOR = '    function getSafeIcon(item): string {'
HOOK = '''        const replacement = root.iconizeLookup(item);
        if (replacement) return replacement;
'''
BLOCK = BEGIN + """
    property var iconizeConfig: ({})
    FileView {
        path: (Quickshell.env("XDG_CONFIG_HOME") || Quickshell.env("HOME") + "/.config") + "/iconize/config.json"
        watchChanges: true
        onFileChanged: reload()
        onLoaded: {
            try { root.iconizeConfig = JSON.parse(text()) }
            catch (e) { console.warn("Iconize: invalid configuration") }
        }
        onLoadFailed: root.iconizeConfig = ({})
    }

    function iconizeLookup(item): string {
        if (!item) return "";
        const cfg = root.iconizeConfig;
        const aliases = cfg.tray || {};
        const candidates = [item.iconizeId, item.id, item.title, item.tooltipTitle];
        const known = getProblematicAppInfo(item);
        if (known) candidates.push(known.launch);
        for (const candidate of candidates) {
            const key = String(candidate || "").trim().toLowerCase();
            if (!key) continue;
            for (const id of Object.keys(aliases)) {
                if (!aliases[id].includes(key)) continue;
                const icon = (cfg.trayIcons?.overrides ?? cfg.overrides)?.[id];
                if (icon && icon.startsWith("/")) return "file://" + icon;
                if (icon) return Quickshell.iconPath(icon, true);
            }
        }
        return "";
    }
""" + END + '\n'


def service():
    return core.config_path().parents[1] / 'quickshell/inir/services/TrayService.qml'


def connected():
    try:
        text = service().read_text()
        return BEGIN in text and HOOK in text
    except OSError:
        return False


@dataclass(frozen=True)
class TrayApp:
    app_id: str
    name: str
    icon: str
    revision: int = 0


def live_apps(items, config):
    """Use exactly the path/name from Ryoku's SNI host, including live pixmaps."""
    result = []
    saved = config.get('tray', {})
    for item in items:
        if not isinstance(item, dict):
            continue
        identity = str(item.get('id') or '').strip()
        title = str(item.get('title') or '').strip()
        service_id = str(item.get('service') or '').strip()
        key = identity or title or service_id
        if not key:
            continue
        # Some AppIndicators regenerate an id containing the PID on every launch.
        if title and (key.startswith('tray-icon tray app ') or
                      re.fullmatch(r'(?=.*[A-Z])(?=.*[a-z])[A-Za-z]{10}', key) and
                      '/org/ayatana/NotificationItem/' in service_id):
            key = title
        # Chromium hosts give unrelated applications the same generic id.
        if re.fullmatch(r'chrome_status_icon_\d+', identity):
            tooltip = item.get('tooltip')
            if not title and isinstance(tooltip, dict):
                title = str(tooltip.get('title') or '').partition('\n')[0].strip()
            key = title or key
        for candidate in (key, title):
            existing = next((k for k, names in saved.items() if candidate.lower() in names), None)
            if existing:
                key = existing
                break
        icon = str(item.get('iconPath') or item.get('iconName') or '')
        if icon.startswith('file://'):
            icon = unquote(urlsplit(icon).path)
        revision = 0
        if icon.startswith('/'):
            try:
                revision = os.stat(icon).st_mtime_ns
            except OSError:
                icon = str(item.get('iconName') or '')
        name = title or re.sub(r'_status_icon_\d+$', '', identity) or key
        result.append(TrayApp(key, name, icon, revision))
    return result


def subscribe(stop, callback):
    """Follow full tray snapshots on a worker. Reconnect if Ryoku restarts."""
    path = os.path.join(os.environ.get('XDG_RUNTIME_DIR') or '/tmp', 'ryoku-shell.sock')
    while not stop.is_set():
        try:
            with socket.socket(socket.AF_UNIX) as sock:
                sock.settimeout(1)
                sock.connect(path)
                sock.sendall(b'subscribe tray\n')
                data = bytearray()
                while not stop.is_set():
                    try:
                        chunk = sock.recv(65536)
                    except socket.timeout:
                        continue
                    if not chunk:
                        raise ConnectionError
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
        except (OSError, ValueError):
            if not stop.is_set():
                callback(None)
                stop.wait(3)


def publish_patches(changes):
    """Validate all edits before publishing. Retain the original shell files."""
    pending = []
    for path, text in changes.items():
        old = path.read_bytes()
        if old != text.encode():
            if path.is_symlink():
                raise ValueError(f'Нельзя заменить ссылку {path.name}')
            pending.append((path, old, text.encode(), path.stat().st_mode & 0o777))
    for path, *_ in pending:
        backup = path.with_suffix('.qml.before-iconize')
        if not backup.exists():
            shutil.copy2(path, backup)
    written = []
    try:
        for path, old, new, mode in pending:
            if path.read_bytes() != old:
                raise ValueError(f'Файл {path.name} изменился. Повторите применение')
            core._publish(path, new, mode)
            written.append((path, old, mode))
    except Exception:
        for path, old, mode in reversed(written):
            core._publish(path, old, mode)
        raise
    return bool(written)


def install():
    path = service()
    if not path.is_file():
        raise ValueError('Не найден трей Ryoku Iris')
    text = path.read_text()
    if BEGIN in text:
        if text.count(BEGIN) != 1 or text.count(END) != 1 or HOOK not in text:
            raise ValueError('Повреждена интеграция Iconize')
        text = text[:text.index(BEGIN)] + text[text.index(END) + len(END):].lstrip('\n')
        text = text.replace(HOOK, '', 1)
    if text.count(ANCHOR + '\n') != 1 or 'import Quickshell.Io' not in text:
        raise ValueError('Версия TrayService.qml не поддерживается')
    changes = {path: text.replace(ANCHOR + '\n', BLOCK + ANCHOR + '\n' + HOOK)}
    proxy = path.with_name('SystemTray.qml')
    if proxy.is_file():
        source = proxy.read_text()
        anchor = '            service: String(raw.service ?? ""),'
        if anchor in source and 'iconizeId:' not in source:
            source = source.replace(anchor, '            iconizeId: String(raw.id ?? ""),\n' + anchor, 1)
        changes[proxy] = source.replace('raw.iconPath ?? raw.iconName ?? ""', 'raw.iconPath || raw.iconName || ""')
    return publish_patches(changes)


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


def supported():
    if desktop() in ('KDE', 'GNOME', 'Xfce', 'Cinnamon', 'MATE', 'LXQt'):
        return False
    try:
        text = service().read_text()
        return ANCHOR in text and 'import Quickshell.Io' in text
    except OSError:
        return False
