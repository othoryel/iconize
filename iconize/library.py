"""Local collections, portable packs and bounded, immutable icon history."""
from __future__ import annotations

import base64
import copy
import hashlib
import json
from io import BytesIO
from pathlib import Path
from datetime import datetime
from . import core

SECTIONS = ('overrides', 'sources', 'scales')
LIMIT = 64 * 1024 * 1024


def read(name, default):
    path = core.data_dir() / (name + '.json')
    return json.loads(path.read_text()) if path.exists() else copy.deepcopy(default)


def write(name, value):
    core._publish(core.data_dir() / (name + '.json'), json.dumps(value, ensure_ascii=False).encode(), 0o600)


def state(config):
    return {k: copy.deepcopy(config.get(k, {})) for k in (*SECTIONS, 'trayIcons', 'tray')}


def pin(value):
    path = Path(value).expanduser()
    if not path.is_file():
        return value
    data = path.read_bytes()
    target = core.data_dir() / 'library-assets' / (hashlib.sha256(data).hexdigest() + path.suffix.lower())
    core._publish(target, data, 0o600)
    return str(target)


def freeze(config):
    result = state(config)
    for scope in (result, result.get('trayIcons', {})):
        for section in ('overrides', 'sources'):
            for key, value in scope.get(section, {}).items():
                if section == 'sources':
                    value = core.source_for(scope, key)
                    if value.startswith(('https://', 'http://')):
                        value = str(core.download_path(value))
                scope[section][key] = pin(value)
    return result


def record(previous, current):
    if state(previous) == state(current):
        return
    items = read('history', [])
    saved = read('history-current', {})
    before = saved['state'] if saved.get('key') == state(previous) else freeze(previous)
    after = freeze(current)
    items.append({'time': datetime.now().isoformat(timespec='seconds'), 'state': before})
    write('history', items[-40:])
    write('history-current', {'key': state(current), 'state': after})


def restore(target):
    previous = core.load_config()
    updated = copy.deepcopy(previous)
    updated.update(copy.deepcopy(target))
    # Validate images before modifying any desktop entries.
    for scope in (updated, updated.get('trayIcons', {})):
        for key, value in list(scope.get('overrides', {}).items()):
            source = core.source_for(scope, key)
            if '/' in source:
                core._set_image(scope, key, source, scope.get('scales', {}).get(key, 1))
    errors = core.sync(updated)
    if errors:
        core.sync(previous)
        core.save_config(previous, history=False)
        raise RuntimeError('; '.join(errors))
    core.save_config(updated)


def undo():
    items = read('history', [])
    if not items:
        raise ValueError('История пуста')
    restore(items[-1]['state'])
    write('history', items[:-1])


def normalized(value):
    if value.startswith(('http://', 'https://')):
        value = str(core.download_url(value))
    if '/' not in value:
        path = core._locate_theme_icon(value)
        if path is None:
            raise ValueError('Не найдена иконка темы: ' + value)
        value = str(path)
    frame = core.icon_frame(value)
    box = frame.getchannel('A').getbbox()
    if box is None:
        raise ValueError('Изображение полностью прозрачное')
    frame = frame.crop(box)
    buffer = BytesIO()
    frame.save(buffer, 'PNG')
    data = buffer.getvalue()
    path = core.data_dir() / 'library-assets' / (hashlib.sha256(data).hexdigest() + '.png')
    core._publish(path, data, 0o600)
    return str(path)


def batch(apps, *, scale=None, normalize=False, reset=False, in_tray=False):
    config = core.load_config()
    target = state(config)
    scope = target.setdefault('trayIcons', {}) if in_tray else target
    for section in SECTIONS:
        scope.setdefault(section, {})
    for app in apps:
        key = app.app_id
        if reset:
            for section in SECTIONS:
                scope[section].pop(key, None)
            if in_tray:
                target['tray'].pop(key, None)
            continue
        value = core.source_for(scope, key) or app.icon
        if normalize:
            value = normalized(value)
        core._set_image(scope, key, value, scale if scale is not None else scope['scales'].get(key, 1))
        if in_tray:
            from . import tray
            target['tray'][key] = tray.aliases(key, app.name)
    restore(target)


def pack(name, selected=None):
    name = name.strip()
    if not name or len(name) > 100:
        raise ValueError('Название должно содержать от 1 до 100 символов')
    config = core.load_config()
    names = {a.app_id: a.name for a in core.list_apps()}
    entries = []
    for kind, scope in [('dock', config), ('tray', config.get('trayIcons', {}))]:
        for key in scope.get('overrides', {}):
            if selected is not None and (kind, key) not in selected:
                continue
            value = core.source_for(scope, key)
            if value.startswith(('http://', 'https://')):
                value = str(core.download_url(value))
            if '/' not in value:
                path = core._locate_theme_icon(value)
                if path is None:
                    raise ValueError('Не найдена иконка: ' + value)
                value = str(path)
            frame = core.icon_frame(value)
            frame.thumbnail((2048, 2048))
            buffer = BytesIO()
            frame.save(buffer, 'PNG')
            entries.append(dict(kind=kind, app_id=key, name=names.get(key, key),
                                scale=scope.get('scales', {}).get(key, 1),
                                image=base64.b64encode(buffer.getvalue()).decode()))
    return dict(format='iconize-pack', version=1, name=name, entries=entries)


def validate_pack(data):
    from PIL import Image
    if not isinstance(data, dict) or data.get('format') != 'iconize-pack' or data.get('version') != 1:
        raise ValueError('Неизвестный формат набора')
    if not isinstance(data.get('name'), str) or not 1 <= len(data['name'].strip()) <= 100:
        raise ValueError('Некорректное название набора')
    entries = data.get('entries')
    if not isinstance(entries, list) or len(entries) > 1000:
        raise ValueError('Слишком много иконок')
    seen = set()
    for e in entries:
        if not isinstance(e, dict) or e.get('kind') not in ('dock', 'tray'):
            raise ValueError('Некорректная запись набора')
        key = e.get('app_id')
        if not isinstance(key, str) or not key or len(key) > 256 or '/' in key or '\\' in key:
            raise ValueError('Некорректный идентификатор приложения')
        if (e['kind'], key) in seen:
            raise ValueError('Повторяющееся приложение')
        seen.add((e['kind'], key))
        if not isinstance(e.get('name'), str):
            raise ValueError('Некорректное имя приложения')
        scale = core.normalize_scale(e.get('scale', 1))
        if scale != e.get('scale', 1):
            raise ValueError('Масштаб вне диапазона')
        raw = base64.b64decode(e['image'], validate=True)
        if len(raw) > 10 * 1024 * 1024:
            raise ValueError('Слишком большая иконка')
        with Image.open(BytesIO(raw)) as im:
            if im.format != 'PNG' or max(im.size) > 2048:
                raise ValueError('Ожидается PNG до 2048 пикселей')
            im.verify()
    return data


def import_pack(path):
    path = Path(path)
    if path.stat().st_size > LIMIT:
        raise ValueError('Набор превышает 64 МиБ')
    data = validate_pack(json.loads(path.read_text()))
    save_pack(data)
    return data


def save_pack(data):
    validate_pack(data)
    items = read('packs', {})
    items[data['name']] = data
    write('packs', items)


def export_pack(data, path):
    content = json.dumps(data, ensure_ascii=False).encode()
    if len(content) > LIMIT:
        raise ValueError('Набор превышает 64 МиБ')
    core._publish(Path(path), content, 0o600)


def entry_image(entry):
    raw = base64.b64decode(entry['image'], validate=True)
    dest = core.data_dir() / 'library-assets' / (hashlib.sha256(raw).hexdigest() + '.png')
    core._publish(dest, raw, 0o600)
    return str(dest)


def apply_pack(data, mapping):
    validate_pack(data)
    target = state(core.load_config())
    for i, entry in enumerate(data['entries']):
        key = mapping.get(i)
        if not key:
            continue
        kind = entry['kind']
        if kind == 'dock' and core.find_source(key) is None:
            raise ValueError('Приложение не установлено: ' + key)
        scope = target.setdefault('trayIcons', {}) if kind == 'tray' else target
        for section in SECTIONS:
            scope.setdefault(section, {})
        core._set_image(scope, key, entry_image(entry), entry['scale'])
        if kind == 'tray':
            from . import tray
            target['tray'][key] = tray.aliases(key, entry['name'])
    restore(target)


def favorite(value, title, source='', author=''):
    if value.startswith(('https://', 'http://')):
        value = str(core.download_url(value))
    # Keep a private local copy independent of the download cache.
    core.icon_frame(value)
    path = pin(value)
    items = read('favorites', [])
    if not any(item['path'] == path for item in items):
        items.append(dict(path=path, title=title, source=source, author=author))
    write('favorites', items)
