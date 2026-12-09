'''Core logic for Iconize.

The mechanism is deliberately boring and desktop-agnostic: an override is
stored in this app's own JSON config and mirrored into a user .desktop
entry under ~/.local/share/applications/. A user entry shadows the system
entry for every consumer of desktop entries (dock, launcher, search), so
the custom icon applies everywhere without patching the shell.

Scaling is expressed by rendering the chosen icon onto a transparent
canvas: a scale below 1.0 leaves padding (the icon looks smaller), a
scale above 1.0 fills more of the canvas.
'''
from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
from dataclasses import dataclass
from pathlib import Path

MARKER = '# Managed by Iconize:'
APP_NAME = 'iconize'
CANVAS = 1024
BASE = 512


def _xdg(env_name, fallback_parts):
    value = os.environ.get(env_name, '').strip()
    if value:
        return Path(value).expanduser()
    return Path.home().joinpath(*fallback_parts)


def config_path():
    return _xdg('XDG_CONFIG_HOME', ('.config',)) / APP_NAME / 'config.json'


def data_dir():
    return _xdg('XDG_DATA_HOME', ('.local', 'share')) / APP_NAME


def icons_dir():
    return data_dir() / 'icons'


def user_apps_dir():
    return _xdg('XDG_DATA_HOME', ('.local', 'share')) / 'applications'


def search_dirs():
    override = os.environ.get('APP_ICON_SWITCHER_SEARCH_DIRS', '').strip()
    if override:
        return [Path(p).expanduser() for p in override.split(os.pathsep) if p]
    dirs = [Path('/usr/share/applications'), Path('/usr/local/share/applications')]
    data_dirs = os.environ.get('XDG_DATA_DIRS', '/usr/local/share:/usr/share')
    for part in data_dirs.split(':'):
        if part:
            dirs.append(Path(part) / 'applications')
    home = Path.home()
    dirs.append(home / '.local/share/flatpak/exports/share/applications')
    dirs.append(Path('/var/lib/flatpak/exports/share/applications'))
    seen = []
    for d in dirs:
        if d not in seen:
            seen.append(d)
    return seen


@dataclass
class DesktopApp:
    app_id: str
    name: str
    icon: str
    path: str
    original_icon: str
    managed: bool = False


def _candidates(filename):
    stem = filename[:-len('.desktop')] if filename.endswith('.desktop') else filename
    values = {filename, stem, stem.lower(), stem.split('.')[-1].lower()}
    return {v.lower() for v in values}


def _parse_desktop(path):
    try:
        text = path.read_text(encoding='utf-8', errors='ignore')
    except OSError:
        return None
    managed = text.startswith(MARKER)
    fields = {}
    in_main = False
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith('['):
            in_main = stripped == '[Desktop Entry]'
            continue
        if in_main and '=' in line:
            key, value = line.split('=', 1)
            fields.setdefault(key.strip(), value.strip())
    if fields.get('Type', 'Application') != 'Application':
        return None
    if fields.get('Hidden', '').lower() == 'true':
        return None
    if fields.get('NoDisplay', '').lower() == 'true':
        return None
    app_id = path.name[:-len('.desktop')] if path.name.endswith('.desktop') else path.name
    name = fields.get('Name') or app_id
    icon = fields.get('Icon', '')
    return DesktopApp(app_id=app_id, name=name, icon=icon, path=str(path), original_icon=icon, managed=managed)


def list_apps():
    entries = {}
    for directory in search_dirs():
        if not directory.is_dir():
            continue
        for path in sorted(directory.glob('*.desktop')):
            app = _parse_desktop(path)
            if app:
                entries[path.name.lower()] = app
    user_dir = user_apps_dir()
    if user_dir.is_dir():
        for path in sorted(user_dir.glob('*.desktop')):
            app = _parse_desktop(path)
            if not app:
                continue
            key = path.name.lower()
            if app.managed and key in entries:
                entries[key].managed = True
                entries[key].path = str(path)
            else:
                entries[key] = app
    return sorted(entries.values(), key=lambda a: a.name.lower())


def find_source(key):
    wanted = str(key).strip().lower()
    for directory in search_dirs() + [user_apps_dir()]:
        if not directory.is_dir():
            continue
        for path in sorted(directory.glob('*.desktop')):
            if wanted in _candidates(path.name):
                return path
    return None


def load_config():
    path = config_path()
    if not path.is_file():
        return {'overrides': {}, 'scales': {}}
    try:
        data = json.loads(path.read_text(encoding='utf-8'))
    except (OSError, ValueError):
        return {'overrides': {}, 'scales': {}}
    return {'overrides': dict(data.get('overrides') or {}), 'scales': dict(data.get('scales') or {})}


def save_config(config):
    path = config_path()
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(config, indent=2, ensure_ascii=False) + chr(10), encoding='utf-8')


def _sanitize(app_id):
    return re.sub(r'[^A-Za-z0-9._-]', '_', str(app_id))


def _render_with_pillow(src, dest, scale):
    from PIL import Image
    target = max(16, min(CANVAS, int(round(BASE * scale))))
    with Image.open(src) as im:
        im.load()
        frame = im.convert('RGBA')
        ratio = target / max(frame.width, frame.height)
        size = (max(1, int(round(frame.width * ratio))), max(1, int(round(frame.height * ratio))))
        frame = frame.resize(size, Image.LANCZOS)
    canvas = Image.new('RGBA', (CANVAS, CANVAS), (0, 0, 0, 0))
    canvas.alpha_composite(frame, ((CANVAS - frame.width) // 2, (CANVAS - frame.height) // 2))
    dest.parent.mkdir(parents=True, exist_ok=True)
    canvas.save(dest, 'PNG')
    return str(dest)


def render_icon(src, dest, scale):
    src = Path(src).expanduser()
    dest = Path(dest).expanduser()
    if src.suffix.lower() == '.svg':
        try:
            import gi
            gi.require_version('GdkPixbuf', '2.0')
            from gi.repository import GdkPixbuf
            target = max(16, min(CANVAS, int(round(BASE * scale))))
            pixbuf = GdkPixbuf.Pixbuf.new_from_file_at_size(str(src), target, target)
            tmp = dest.with_suffix('.tmp.png')
            tmp.parent.mkdir(parents=True, exist_ok=True)
            pixbuf.savev(str(tmp), 'png', [], [])
            try:
                return _render_with_pillow(tmp, dest, 1.0 if target == BASE else scale * BASE / target)
            finally:
                tmp.unlink(missing_ok=True)
        except Exception:
            pass
    return _render_with_pillow(src, dest, scale)


def _locate_theme_icon(name):
    roots = [Path.home() / '.local/share/icons', Path.home() / '.icons', Path('/usr/share/icons'), Path('/usr/share/pixmaps')]
    best = None
    for root in roots:
        if not root.is_dir():
            continue
        for suffix in ('.svg', '.png'):
            for hit in root.rglob(name + suffix):
                if suffix == '.svg':
                    return hit
                if best is None or hit.stat().st_size > best.stat().st_size:
                    best = hit
    return best


def prepare_icon(app_id, icon_value, scale=1.0):
    value = str(icon_value).strip()
    if not value:
        raise ValueError('icon value is empty')
    scale = max(0.5, min(2.0, float(scale or 1.0)))
    path = Path(value).expanduser()
    if '/' in value or path.is_file():
        if not path.is_file():
            raise FileNotFoundError('icon file not found: ' + value)
        if path.suffix.lower() == '.icns' or abs(scale - 1.0) > 0.001:
            return render_icon(path, icons_dir() / (_sanitize(app_id) + '.png'), scale)
        return str(path.resolve())
    if abs(scale - 1.0) > 0.001:
        located = _locate_theme_icon(value)
        if located is not None:
            return render_icon(located, icons_dir() / (_sanitize(app_id) + '.png'), scale)
    return value


def write_override(key, icon):
    src = find_source(key)
    if src is None:
        raise FileNotFoundError('no .desktop entry found for ' + str(key))
    lines = src.read_text(encoding='utf-8', errors='ignore').splitlines()
    lines = [line for line in lines if not line.startswith(MARKER)]
    header = None
    icon_line = None
    in_main = False
    for i, line in enumerate(lines):
        stripped = line.strip()
        if stripped.startswith('['):
            in_main = stripped == '[Desktop Entry]'
            if in_main:
                header = i
            elif header is not None:
                break
            continue
        if in_main and line.startswith('Icon='):
            icon_line = i
            break
    if icon_line is not None:
        lines[icon_line] = 'Icon=' + icon
    elif header is not None:
        lines.insert(header + 1, 'Icon=' + icon)
    else:
        lines.insert(0, 'Icon=' + icon)
    lines.insert(0, MARKER + ' ' + str(key))
    dest = user_apps_dir() / src.name
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text(chr(10).join(lines) + chr(10), encoding='utf-8')
    return str(dest)


def cleanup(config):
    active = {str(k).strip().lower() for k in (config.get('overrides') or {})}
    removed = []
    user_dir = user_apps_dir()
    if not user_dir.is_dir():
        return removed
    for path in sorted(user_dir.glob('*.desktop')):
        try:
            first = path.read_text(encoding='utf-8', errors='ignore').splitlines()[0].strip()
        except (OSError, IndexError):
            continue
        if first.startswith(MARKER):
            key = first[len(MARKER):].strip().lower()
            if key not in active:
                path.unlink(missing_ok=True)
                removed.append(str(path))
    return removed


def sync(config=None):
    config = config or load_config()
    errors = []
    cleanup(config)
    for key, icon in (config.get('overrides') or {}).items():
        if isinstance(icon, str) and icon.strip():
            try:
                write_override(str(key), icon.strip())
            except OSError as exc:
                errors.append(str(exc))
    updater = shutil.which('update-desktop-database')
    if updater:
        subprocess.run([updater, str(user_apps_dir())], check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return errors


def set_override(app_id, icon_value, scale=1.0):
    prepared = prepare_icon(app_id, icon_value, scale)
    config = load_config()
    config['overrides'][str(app_id)] = prepared
    scale = max(0.5, min(2.0, float(scale or 1.0)))
    if abs(scale - 1.0) < 0.01:
        config['scales'].pop(str(app_id), None)
    else:
        config['scales'][str(app_id)] = round(scale, 2)
    save_config(config)
    errors = sync(config)
    if errors:
        raise RuntimeError('; '.join(errors))
    return prepared


def reset_override(app_id):
    config = load_config()
    config['overrides'].pop(str(app_id), None)
    config['scales'].pop(str(app_id), None)
    save_config(config)
    sync(config)


def reset_all():
    config = {'overrides': {}, 'scales': {}}
    save_config(config)
    sync(config)


def import_shima(shell_json=None):
    path = Path(shell_json).expanduser() if shell_json else Path.home() / '.config/ryoku/shell.json'
    data = json.loads(path.read_text(encoding='utf-8'))
    appearance = data.get('inir', {}).get('appearance', {})
    overrides = appearance.get('appIconOverrides') or {}
    scales = appearance.get('appIconSizes') or {}
    config = load_config()
    imported = 0
    for app_id, icon in overrides.items():
        if not isinstance(icon, str) or not icon.strip():
            continue
        scale = float(scales.get(app_id, 1.0) or 1.0)
        try:
            config['overrides'][str(app_id)] = prepare_icon(app_id, icon, scale)
        except (OSError, ValueError):
            config['overrides'][str(app_id)] = icon
        if abs(scale - 1.0) >= 0.01:
            config['scales'][str(app_id)] = round(max(0.5, min(2.0, scale)), 2)
        imported += 1
    save_config(config)
    sync(config)
    return imported
