"""Desktop-independent logic for the Iconize comparison canvas."""
from io import BytesIO
import json

from . import core, palette


def pin_path():
    return core.config_path().parents[1] / 'ryoku/shell.json'


def pins():
    """Follow Ryoku's top-level dock, independently of its current design."""
    try:
        data = json.loads(pin_path().read_text(encoding='utf-8'))
    except (OSError, ValueError):
        return []
    dock = data.get('dock') if isinstance(data, dict) else None
    ids = dock.get('pinned') if isinstance(dock, dict) else None
    if not isinstance(ids, list):
        return []
    return [key for key in ids if isinstance(key, str) and key]


def matches(app, query):
    text = f'{app.name} {app.app_id}'.casefold()
    return all(word in text for word in query.casefold().split())


def neighbours(apps, selected, *, chosen=None, pins=()):
    """Preserve pin order, including ids that literally end with .desktop."""
    if chosen is None and pins:
        by_id = {a.app_id.casefold(): a for a in apps}
        keys = []
        for raw in pins:
            key = raw.casefold()
            if key not in by_id:
                key = key.removesuffix('.desktop')
            if key in by_id and key not in keys:
                keys.append(key)
        if keys:
            group = [by_id[key] for key in keys]
            active = selected.app_id.casefold()
            if active in keys:
                start = max(0, min(keys.index(active) - 3, len(keys) - 7))
                return group[start:start + 7]
            apps = group
    group = [a for a in apps if a.app_id != selected.app_id
             and (chosen is None or a.app_id in chosen)][:6]
    group.insert(min(len(group), (len(group) + 1) // 2), selected)
    return group


def render_png(frame, scale, effect):
    canvas = core.scaled_canvas(frame, scale)
    if effect:
        canvas = palette.colorize(canvas, effect['colors'], effect['discrete'])
    out = BytesIO()
    canvas.save(out, 'PNG')
    return out.getvalue()


def variants(app_id):
    """Offer one copy of each local artwork without applying an entire pack."""
    from . import library
    choices, seen = [], set()
    for title, pack in library.read('packs', {}).items():
        for entry in pack['entries']:
            if entry['app_id'].casefold() != app_id.casefold():
                continue
            path = library.entry_image(entry)
            if path not in seen:
                seen.add(path)
                choices.append((title, path, core.normalize_scale(entry.get('scale', 1))))
    return choices
