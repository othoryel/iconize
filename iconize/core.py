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

import hashlib
import json
import math
import os
import re
import shutil
import subprocess
import tempfile
import time
from io import BytesIO
from dataclasses import dataclass
from pathlib import Path

MARKER = '# Managed by Iconize:'
APP_NAME = 'iconize'
CANVAS = 1024
BASE = 512
MAX_SCALE = 3.0
MIN_SCALE = 0.5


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


def cache_dir():
    return _xdg('XDG_CACHE_HOME', ('.cache',)) / APP_NAME / 'downloads'


def download_path(url):
    import urllib.parse
    suffix = Path(urllib.parse.urlparse(url).path).suffix.lower()
    if suffix not in ('.png', '.svg', '.icns', '.jpg', '.jpeg', '.webp'):
        suffix = '.png'
    return cache_dir() / (hashlib.sha256(url.encode('utf-8')).hexdigest()[:32] + suffix)


def download_url(url, timeout=30.0):
    '''Download an icon file into the local cache and return its path.

    The cache file name is a hash of the URL, so picking the same icon
    twice never downloads it twice. Raises ValueError for a bad URL and
    OSError for network/size problems.'''
    import urllib.error
    import urllib.parse
    import urllib.request
    url = str(url).strip()
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme not in ('http', 'https') or not parsed.netloc:
        raise ValueError('bad download url: ' + url)
    dest = download_path(url)
    if dest.is_file() and dest.stat().st_size > 0:
        return dest
    dest.parent.mkdir(parents=True, exist_ok=True)
    request = urllib.request.Request(url, headers={'User-Agent': 'iconize/1.0'})
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            data = response.read(10 * 1024 * 1024 + 1)
    except (urllib.error.URLError, TimeoutError) as exc:
        raise OSError('download failed: ' + str(exc)) from exc
    if not data:
        raise OSError('download failed: empty response')
    if len(data) > 10 * 1024 * 1024:
        raise OSError('download failed: file too large')
    _publish(dest, data)
    return dest


def user_apps_dir():
    return _xdg('XDG_DATA_HOME', ('.local', 'share')) / 'applications'


def search_dirs():
    override = os.environ.get('APP_ICON_SWITCHER_SEARCH_DIRS', '').strip()
    if override:
        return [Path(p).expanduser() for p in override.split(os.pathsep) if p]
    dirs = []
    data_dirs = os.environ.get('XDG_DATA_DIRS', '/usr/local/share:/usr/share')
    for part in data_dirs.split(':'):
        if part:
            dirs.append(Path(part) / 'applications')
    home = Path.home()
    dirs.append(home / '.local/share/flatpak/exports/share/applications')
    dirs.append(Path('/var/lib/flatpak/exports/share/applications'))
    dirs.append(Path('/var/lib/snapd/desktop/applications'))
    dirs.append(home / '.nix-profile/share/applications')
    dirs.append(Path('/run/current-system/sw/share/applications'))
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
    # A launcher can hide from the app menu while still representing a dock window.
    if fields.get('NoDisplay', '').lower() == 'true' and not fields.get('StartupWMClass'):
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
            if app and path.name.lower() not in entries:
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
                entries[key].icon = app.icon
            else:
                entries[key] = app
            if app.managed:
                # The user launcher may be the only original, as with AppImages.
                original = _parse_desktop(data_dir() / 'desktop-originals' / path.name)
                if original:
                    entries[key].original_icon = original.icon
    return sorted(entries.values(), key=lambda a: a.name.lower())


def _is_managed(path):
    try:
        with path.open(encoding='utf-8', errors='ignore') as handle:
            return handle.readline().startswith(MARKER)
    except OSError:
        return False


def find_source(key):
    wanted = str(key).strip().lower()
    dirs = [user_apps_dir()] + search_dirs()
    for exact in (True, False):
        for allow_managed in (False, True):
            for directory in dirs:
                if not directory.is_dir():
                    continue
                for path in sorted(directory.glob('*.desktop')):
                    matches = Path(path.name).stem.lower() == wanted if exact else wanted in _candidates(path.name)
                    if matches and (allow_managed or not _is_managed(path)):
                        return path
    return None


def load_config():
    path = config_path()
    if not path.is_file():
        return {'overrides': {}, 'scales': {}, 'sources': {}}
    data = json.loads(path.read_text(encoding='utf-8'))
    if not isinstance(data, dict) or not isinstance(data.get('overrides'), dict):
        raise ValueError('Повреждён файл настроек Iconize')
    for key in ('scales', 'sources'):
        if not isinstance(data.setdefault(key, {}), dict):
            raise ValueError('Повреждён файл настроек Iconize')
    if data.get('tray') and 'trayIcons' not in data:
        data['trayIcons'] = {section: {k: data[section][k] for k in data['tray'] if k in data[section]}
                             for section in ('overrides', 'sources', 'scales')}
    return data


def config_value(mapping, key, default=''):
    mapping = mapping or {}
    if key in mapping:
        return mapping[key]
    wanted = str(key).lower()
    for name, value in mapping.items():
        if str(name).lower() == wanted:
            return value
    return default


def _publish(path, content, mode=0o644):
    """Readers (including desktop file monitors) must only see complete files."""
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.is_file() and path.read_bytes() == content:
        return False
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as handle:
        tmp = Path(handle.name)
        try:
            handle.write(content)
            handle.flush()
            tmp.chmod(mode)
            tmp.replace(path)
        finally:
            tmp.unlink(missing_ok=True)
    return True


def save_config(config, *, history=True):
    if history:
        from . import library
        library.record(load_config(), config)
    _publish(config_path(), (json.dumps(config, indent=2, ensure_ascii=False) + chr(10)).encode(), 0o600)


def _sanitize(app_id):
    return re.sub(r'[^A-Za-z0-9._-]', '_', str(app_id))


def _is_render(path):
    return path.suffix.lower() == '.png' and path.parent.resolve() == icons_dir().resolve()


def icon_frame(src, *, crop_render=True):
    """Decode the same unscaled artwork for both the editor and the renderer."""
    from PIL import Image
    path = Path(src).expanduser()
    src = path
    if path.suffix.lower() == '.svg':
        import gi
        gi.require_version('GdkPixbuf', '2.0')
        from gi.repository import GdkPixbuf, GLib
        try:
            pixbuf = GdkPixbuf.Pixbuf.new_from_file_at_size(str(path), CANVAS, CANVAS)
            src = BytesIO(pixbuf.save_to_bufferv('png', [], [])[1])
        except GLib.Error as exc:
            raise ValueError(f'Не удалось открыть SVG: {path.name}') from exc
    with Image.open(src) as im:
        frame = im.convert('RGBA')
    # Legacy Iconize PNGs already include our transparent canvas.
    if crop_render and _is_render(path):
        bbox = frame.getchannel('A').getbbox()
        if bbox:
            frame = frame.crop(bbox)
    return frame


def normalize_scale(value):
    scale = float(value)
    if not math.isfinite(scale) or scale <= 0:
        raise ValueError('Масштаб должен быть положительным числом')
    return round(max(MIN_SCALE, min(MAX_SCALE, scale)), 2)


def scaled_canvas(frame, scale, side=CANVAS):
    """Keep the original 100% reference. Zoom past 200% crops around the center."""
    from PIL import Image
    target = round(side * BASE * normalize_scale(scale) / CANVAS)
    ratio = target / max(frame.size)
    size = tuple(max(1, round(dim * ratio)) for dim in frame.size)
    frame = frame.resize(size, Image.LANCZOS)
    canvas = Image.new('RGBA', (side, side))
    canvas.alpha_composite(frame, ((side - frame.width) // 2, (side - frame.height) // 2))
    return canvas


def render_icon(src, dest, scale):
    canvas = scaled_canvas(icon_frame(src), scale)
    png = BytesIO()
    canvas.save(png, 'PNG')
    _publish(Path(dest).expanduser(), png.getvalue())
    return str(dest)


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


def _cleanup_old_renders(config):
    # A running dock may still hold the previous URL. Never delete sources,
    # unhashed legacy files, or another app's active icon.
    keep = {Path(value).expanduser().resolve() for scope in (config, config.get('trayIcons', {}))
            for section in ('overrides', 'sources') for value in scope.get(section, {}).values() if isinstance(value, str) and '/' in value}
    cutoff = time.time() - 86400
    for path in icons_dir().glob('*.png'):
        if not re.fullmatch(r'.+-[0-9a-f]{16}\.png', path.name):
            continue
        try:
            if path.resolve() not in keep and path.stat().st_mtime < cutoff:
                path.unlink(missing_ok=True)
        except OSError:
            continue


def _snapshot(app_id, path):
    key = hashlib.sha256(f'{app_id}:{path.absolute()}'.encode()).hexdigest()[:24]
    return data_dir() / 'sources' / (key + path.suffix.lower())


def _prepare_path(app_id, path, scale):
    path = Path(path).expanduser()
    content = path.read_bytes()
    # Version the rendering rule as well as the pixels. Old 1x files were raw copies.
    digest = hashlib.sha256(content + f':v2:{_is_render(path)}:{scale:.2f}'.encode()).hexdigest()[:16]
    dest = icons_dir() / f'{_sanitize(app_id)}-{digest}.png'
    if not dest.is_file() or not dest.stat().st_size:
        render_icon(path, dest, scale)
    if not _is_render(path) and path.parent != data_dir() / 'sources':
        _publish(_snapshot(app_id, path), content, 0o600)
    return str(dest)


def source_for(config, app_id):
    """Prefer the original, then its private copy, then a fixed legacy render."""
    icon = config_value(config['overrides'], app_id)
    source = config_value(config.get('sources'), app_id) or icon
    if not source or '/' not in source:
        return source
    if source.startswith(('https://', 'http://')):
        cached = download_path(source)
        backup = _snapshot(app_id, cached)
        return str(backup) if not cached.exists() and backup.is_file() else source
    path = Path(source).expanduser()
    if path.is_file():
        return source
    backup = _snapshot(app_id, path)
    if backup.is_file():
        return str(backup)
    return icon or source


def prepare_icon(app_id, icon_value, scale=1.0):
    value = str(icon_value).strip()
    if not value or len(value.splitlines()) > 1:
        raise ValueError('Некорректное имя иконки')
    scale = normalize_scale(scale)
    if value.startswith(('http://', 'https://')):
        return _prepare_path(app_id, download_url(value), scale)
    path = Path(value).expanduser()
    if '/' in value or path.is_file():
        if not path.is_file():
            raise FileNotFoundError('icon file not found: ' + value)
        return _prepare_path(app_id, path, scale)
    if abs(scale - 1.0) > 0.001:
        located = _locate_theme_icon(value)
        if located is not None:
            return _prepare_path(app_id, located, scale)
        raise ValueError('Не найдена иконка темы: ' + value)
    return value


def write_override(key, icon):
    dest, _ = _write_override(key, icon)
    return str(dest)


def _write_override(key, icon):
    src = find_source(key)
    if src is None:
        raise FileNotFoundError('no .desktop entry found for ' + str(key))
    dest = user_apps_dir() / src.name
    backup = data_dir() / 'desktop-originals' / src.name
    if dest.is_file() and not _is_managed(dest):
        _publish(backup, dest.read_bytes(), dest.stat().st_mode & 0o777)
    if backup.is_file():
        src = backup
    lines = src.read_text(encoding='utf-8', errors='ignore').splitlines()
    lines = [line for line in lines if not line.startswith(MARKER)]
    header = None
    main_has_icon = False
    in_main = False
    for i, line in enumerate(lines):
        stripped = line.strip()
        if stripped.startswith('['):
            in_main = stripped == '[Desktop Entry]'
            if in_main:
                header = i
            continue
        match = re.fullmatch(r'(Icon(?:\[[^]]+\])?)\s*=.*', stripped)
        if match:
            lines[i] = match[1] + '=' + icon
            if in_main and match[1] == 'Icon':
                main_has_icon = True
    if not main_has_icon:
        if header is not None:
            lines.insert(header + 1, 'Icon=' + icon)
        else:
            lines.insert(0, 'Icon=' + icon)
    lines.insert(0, MARKER + ' ' + Path(src.name).stem)
    changed = _publish(dest, (chr(10).join(lines) + chr(10)).encode(), src.stat().st_mode & 0o777)
    return dest, changed


def cleanup(config):
    active = {str(k).strip().lower() for k in (config.get('overrides') or {})}
    for key in list(active):
        src = find_source(key)
        if src is not None:
            active.add(Path(src.name).stem.lower())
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
            if key not in active and Path(path.name).stem.lower() not in active:
                backup = data_dir() / 'desktop-originals' / path.name
                if backup.is_file():
                    _publish(path, backup.read_bytes(), backup.stat().st_mode & 0o777)
                    backup.unlink()
                else:
                    path.unlink(missing_ok=True)
                removed.append(str(path))
    return removed


def sync(config=None):
    if config is None:
        if not config_path().is_file():
            return []
        config = load_config()
    errors = []
    changed = False
    desktop_changed = False
    for key, icon in list((config.get('overrides') or {}).items()):
        if not isinstance(icon, str) or not icon.strip():
            continue
        icon = icon.strip()
        key = str(key)
        sources = config.setdefault('sources', {})
        source = source_for(config, key)
        scale = float(config_value(config.get('scales'), key, 1.0) or 1.0)
        if '/' in icon and not Path(icon).expanduser().is_file():
            try:
                icon = prepare_icon(key, source, scale)
            except (OSError, ValueError) as exc:
                errors.append(str(exc))
                continue
            config['overrides'][key] = icon
            changed = True
        elif not config_value(sources, key):
            # Pin a legacy output as the source without scaling it again on startup.
            sources[key] = icon
            changed = True
            if not _is_render(Path(icon)):
                try:
                    icon = prepare_icon(key, icon, scale)
                    config['overrides'][key] = icon
                except (OSError, ValueError) as exc:
                    errors.append(str(exc))
                    continue
        try:
            _, updated = _write_override(key, icon)
            desktop_changed |= updated
        except OSError as exc:
            errors.append(str(exc))
    settings = config.get('trayIcons', {})
    for key, path in settings.get('overrides', {}).items():
        if '/' in path and not Path(path).is_file():
            try:
                _set_image(settings, key, path, settings['scales'].get(key, 1.0))
                changed = True
            except (OSError, ValueError) as exc:
                errors.append(str(exc))
    if changed:
        save_config(config)
    removed = cleanup(config)
    if not errors:
        _cleanup_old_renders(config)
    updater = shutil.which('update-desktop-database')
    if updater and (desktop_changed or removed):
        subprocess.run([updater, str(user_apps_dir())], check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if (desktop_changed or removed) and 'kde' in os.environ.get('XDG_CURRENT_DESKTOP', '').lower():
        rebuild = shutil.which('kbuildsycoca6') or shutil.which('kbuildsycoca5')
        if rebuild:
            subprocess.run([rebuild], check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return errors


def tray_settings(config):
    settings = config.setdefault('trayIcons', {})
    for key in ('overrides', 'sources', 'scales'):
        settings.setdefault(key, {})
    return settings


def set_tray(app_id, icon_value, scale, aliases):
    config = load_config()
    prepared = _set_image(tray_settings(config), app_id, icon_value, scale)
    config.setdefault('tray', {})[app_id] = aliases
    save_config(config)
    return prepared


def reset_tray(app_id):
    config = load_config()
    config.get('tray', {}).pop(app_id, None)
    for section in tray_settings(config).values():
        section.pop(app_id, None)
    save_config(config)


def _set_image(config, canonical, icon_value, scale):
    value = str(icon_value).strip()
    current = config_value(config['overrides'], canonical)
    original = config_value(config['sources'], canonical)
    if value.startswith('~/'):
        value = str(Path(value).expanduser())
    if value and value in (current, original):
        value = source_for(config, canonical)
    if not value.startswith(('https://', 'http://')) and Path(value).expanduser().is_file():
        value = str(Path(value).expanduser().absolute())
    prepared = prepare_icon(canonical, value, scale)
    source_value = value
    if original and '/' in original:
        path = download_path(original) if original.startswith(('https://', 'http://')) else Path(original).expanduser()
        if Path(value) == _snapshot(canonical, path):
            source_value = original
    if current and current != prepared and _is_render(Path(current)) and Path(current).is_file():
        # The previous image may have been created long before today's edit.
        os.utime(current, follow_symlinks=False)
    config['overrides'][canonical] = prepared
    config.setdefault('sources', {})[canonical] = source_value
    scale = normalize_scale(scale)
    if scale == 1.0:
        config['scales'].pop(canonical, None)
    else:
        config['scales'][canonical] = round(scale, 2)
    return prepared


def set_override(app_id, icon_value, scale=1.0):
    config = load_config()
    src = find_source(app_id)
    if src is None:
        raise FileNotFoundError('no .desktop entry found for ' + str(app_id))
    canonical = src.stem
    prepared = _set_image(config, canonical, icon_value, scale)
    for existing in list(config['overrides']):
        if existing == canonical:
            continue
        existing_src = find_source(existing)
        if existing_src is not None and Path(existing_src.name).stem == canonical:
            config['overrides'].pop(existing, None)
            config['scales'].pop(existing, None)
            config.setdefault('sources', {}).pop(existing, None)
    save_config(config)
    errors = sync(config)
    if errors:
        raise RuntimeError('; '.join(errors))
    return prepared


def reset_override(app_id):
    config = load_config()
    src = find_source(app_id)
    canonical = Path(src.name).stem if src is not None else str(app_id)
    keys = set(config['overrides']) | set(config['scales']) | set(config.get('sources') or {})
    for existing in keys:
        existing_src = find_source(existing) if src is not None else None
        if existing.lower() == canonical.lower() or (existing_src is not None and Path(existing_src.name).stem == canonical):
            config['overrides'].pop(existing, None)
            config['scales'].pop(existing, None)
            config.setdefault('sources', {}).pop(existing, None)
    save_config(config)
    sync(config)


def reset_all():
    config = load_config()
    for key in ('overrides', 'scales', 'sources', 'trayIcons', 'tray'):
        config[key] = {}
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
        src = find_source(app_id)
        if src is None:
            continue
        try:
            _set_image(config, src.stem, icon, scales.get(app_id, 1.0))
        except (OSError, ValueError, TypeError):
            continue
        imported += 1
    save_config(config)
    sync(config)
    return imported
