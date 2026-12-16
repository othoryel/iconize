'''Online icon providers for Iconize.

Keyless sources, best-effort by design — one provider being down (or
unreachable from the user's network, e.g. Iconify behind zapret) must
never break search, it just contributes no hits:

- Apple iTunes Search API (``entity=macSoftware``) — official Mac App
  Store artwork up to 1024x1024 PNG. Primary source.
- Snapcraft — official icons of Linux snaps (256-512px PNG).
- Flathub — official icons of Flatpak apps.
- Dashboard Icons (homarr-labs) — big curated set of service/app icons
  in PNG and SVG, matched by exact slug.
- Wikimedia Commons + Openverse — huge open-licensed image bases,
  good for logos that stores do not carry.
- Simple Icons + Devicon — brand/dev logos as SVG, searched from
  their catalogs (cached on disk for a week).
- Iconify — SVG logo/icon sets; may be unreachable on some networks.

Search never downloads full icons: it only fetches small previews.
The full file is downloaded (and cached) only when the user picks a hit.
'''
from __future__ import annotations

import json
import re
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from pathlib import Path

from . import core
from .catalog import PACKS
from .wintence import ICONS

AUTHOR_PACKS = {"wintence": ICONS, **PACKS}

USER_AGENT = {'User-Agent': 'iconize/1.0'}
APPLE_SEARCH_URL = 'https://itunes.apple.com/search'
ICONIFY_SEARCH_URL = 'https://api.iconify.design/search'
SNAP_SEARCH_URL = 'https://api.snapcraft.io/v2/snaps/find'
FLATHUB_SEARCH_URL = 'https://flathub.org/api/v2/search'
WIKIMEDIA_API_URL = 'https://commons.wikimedia.org/w/api.php'
OPENVERSE_SEARCH_URL = 'https://api.openverse.org/v1/images/'
SIMPLE_ICONS_CATALOG_URL = 'https://cdn.jsdelivr.net/npm/simple-icons@latest/data/simple-icons.json'
DEVICON_CATALOG_URL = 'https://cdn.jsdelivr.net/gh/devicons/devicon@master/devicon.json'
DASHBOARD_ICONS_BASE = 'https://cdn.jsdelivr.net/gh/homarr-labs/dashboard-icons@main'

PROVIDER_LABELS = {
    'apple': 'Apple',
    'ios': 'iOS',
    'selfhst': 'selfh.st',
    'papirus': 'Papirus',
    'macosicons': 'macOSicons',
    'snapcraft': 'Snapcraft',
    'flathub': 'Flathub',
    'dashboard': 'Dashboard',
    'wikimedia': 'Wikimedia',
    'openverse': 'Openverse',
    'simpleicons': 'Simple Icons',
    'devicon': 'Devicon',
    'iconify': 'Iconify',
}

_CATALOG_CACHE: dict[str, list] = {}
_CATALOG_TTL = 7 * 24 * 3600


@dataclass(frozen=True)
class IconHit:
    provider: str
    title: str
    subtitle: str
    preview_url: str
    download_url: str
    ext: str  # 'png' | 'svg' | 'jpg'
    source_url: str = ''

    @property
    def provider_label(self) -> str:
        return PROVIDER_LABELS.get(self.provider, self.provider)


def _request(url: str, timeout: float, headers: dict | None = None,
             data: bytes | None = None, method: str | None = None):
    merged = dict(USER_AGENT)
    if headers:
        merged.update(headers)
    return urllib.request.Request(url, headers=merged, data=data, method=method)


def _get_json(url: str, timeout: float = 15.0, headers: dict | None = None):
    try:
        with urllib.request.urlopen(_request(url, timeout, headers), timeout=timeout) as resp:
            return json.loads(resp.read().decode('utf-8', errors='ignore'))
    except (urllib.error.URLError, TimeoutError, OSError, ValueError):
        return None


def _post_json(url: str, payload: dict, timeout: float = 15.0):
    try:
        body = json.dumps(payload).encode('utf-8')
        req = _request(url, timeout, {'Content-Type': 'application/json'}, data=body)
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return json.loads(resp.read().decode('utf-8', errors='ignore'))
    except (urllib.error.URLError, TimeoutError, OSError, ValueError):
        return None


def _url_exists(url: str, timeout: float = 6.0) -> bool:
    try:
        req = _request(url, timeout, method='HEAD')
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return 200 <= resp.status < 400
    except (urllib.error.URLError, TimeoutError, OSError):
        return False


def _get_catalog(name: str, url: str, timeout: float = 20.0) -> list:
    '''Fetch a JSON catalog, cached in memory and on disk for a week.'''
    if name in _CATALOG_CACHE:
        return _CATALOG_CACHE[name]
    disk = core.cache_dir() / ('catalog-' + name + '.json')
    data = None
    fresh = disk.is_file() and time.time() - disk.stat().st_mtime < _CATALOG_TTL
    if fresh:
        try:
            data = json.loads(disk.read_text(encoding='utf-8'))
        except (OSError, ValueError):
            data = None
    if data is None:
        try:
            with urllib.request.urlopen(_request(url, timeout), timeout=timeout) as resp:
                raw = resp.read(20 * 1024 * 1024)
            data = json.loads(raw.decode('utf-8', errors='ignore'))
            disk.parent.mkdir(parents=True, exist_ok=True)
            disk.write_bytes(raw)
        except (urllib.error.URLError, TimeoutError, OSError, ValueError):
            if disk.is_file():  # stale copy beats nothing
                try:
                    data = json.loads(disk.read_text(encoding='utf-8'))
                except (OSError, ValueError):
                    data = None
    if not isinstance(data, list):
        data = []
    _CATALOG_CACHE[name] = data
    return data


def _clean_query(query: str) -> str:
    return (query or '').strip()


def _limit(limit: int) -> int:
    return max(1, min(25, int(limit)))


def _slug_candidates(query: str) -> list[str]:
    lowered = query.strip().lower()
    hyphen = re.sub(r'[^a-z0-9]+', '-', lowered).strip('-')
    compact = re.sub(r'[^a-z0-9]+', '', lowered)
    out = []
    for slug in (hyphen, compact):
        if slug and slug not in out:
            out.append(slug)
    return out


def _title_matches(query: str, title: str) -> bool:
    tokens = [t for t in re.split(r'[^a-z0-9]+', query.lower()) if len(t) >= 3]
    if not tokens:
        return True
    haystack = re.sub(r'[^a-z0-9]+', ' ', title.lower())
    return any(t in haystack for t in tokens)


# --- Apple -----------------------------------------------------------------

def _apple_artwork_1024(url: str) -> str:
    # artworkUrl512 ends with /512x512bb.png (or .jpg) — ask the CDN for
    # 1024 and always PNG: JPG artwork has no transparency, which looks
    # broken as an app icon. The CDN serves the PNG variant for the same
    # artwork path.
    upgraded = re.sub(r'/\d+x\d+bb\.(?:png|jpe?g)$', '/1024x1024bb.png', url)
    if upgraded == url:
        upgraded = url.replace('512x512bb.jpg', '1024x1024bb.png')
        upgraded = upgraded.replace('512x512bb', '1024x1024bb')
    return upgraded


def search_apple(query: str, limit: int = 12, *, ios=False) -> list[IconHit]:
    query = _clean_query(query)
    if len(query) < 2:
        return []
    params = urllib.parse.urlencode({
        'term': query, 'entity': 'software' if ios else 'macSoftware', 'limit': _limit(limit),
    })
    data = _get_json(APPLE_SEARCH_URL + '?' + params)
    if not isinstance(data, dict):
        return []
    hits: list[IconHit] = []
    for item in data.get('results') or []:
        if not isinstance(item, dict):
            continue
        title = str(item.get('trackName') or '').strip()
        artwork = str(item.get('artworkUrl512') or item.get('artworkUrl100') or '').strip()
        if not title or not artwork:
            continue
        hits.append(IconHit(
            provider='ios' if ios else 'apple',
            title=title,
            subtitle=str(item.get('artistName') or '').strip(),
            preview_url=str(item.get('artworkUrl100') or artwork),
            download_url=_apple_artwork_1024(artwork),
            ext='png',
            source_url=str(item.get('trackViewUrl') or ''),
        ))
    return hits


# --- Snapcraft -------------------------------------------------------------

def search_snapcraft(query: str, limit: int = 12) -> list[IconHit]:
    query = _clean_query(query)
    if len(query) < 2:
        return []
    params = urllib.parse.urlencode({'q': query, 'fields': 'title,media,summary'})
    data = _get_json(SNAP_SEARCH_URL + '?' + params, timeout=12.0,
                     headers={'Snap-Device-Series': '16'})
    if not isinstance(data, dict):
        return []
    hits: list[IconHit] = []
    for item in data.get('results') or []:
        if not isinstance(item, dict):
            continue
        snap = item.get('snap') or {}
        title = str(snap.get('title') or item.get('name') or '').strip()
        icons = [m for m in (snap.get('media') or [])
                 if isinstance(m, dict) and m.get('type') == 'icon' and m.get('url')]
        if not title or not icons:
            continue
        icon = max(icons, key=lambda m: int(m.get('width') or 0))
        url = str(icon['url'])
        hits.append(IconHit(
            provider='snapcraft',
            title=title,
            subtitle=str(snap.get('summary') or item.get('name') or '').strip(),
            preview_url=url,
            download_url=url,
            ext='svg' if url.lower().endswith('.svg') else 'png',
            source_url='https://snapcraft.io/' + str(item.get('name') or ''),
        ))
        if len(hits) >= _limit(limit):
            break
    return hits


# --- Flathub ---------------------------------------------------------------

def search_flathub(query: str, limit: int = 12) -> list[IconHit]:
    query = _clean_query(query)
    if len(query) < 2:
        return []
    data = _post_json(FLATHUB_SEARCH_URL, {'query': query, 'filters': []}, timeout=12.0)
    if not isinstance(data, dict):
        return []
    items = data.get('hits') or data.get('results') or data.get('apps') or []
    hits: list[IconHit] = []
    for item in items:
        if not isinstance(item, dict):
            continue
        title = str(item.get('name') or item.get('title') or '').strip()
        icon = str(item.get('icon') or item.get('icon_url') or item.get('iconUrl') or '').strip()
        if not title or not icon.startswith('http'):
            continue
        app_id = str(item.get('app_id') or item.get('id') or '')
        hits.append(IconHit(
            provider='flathub',
            title=title,
            subtitle=str(item.get('summary') or item.get('developer_name') or app_id).strip(),
            preview_url=icon,
            download_url=icon,
            ext='svg' if icon.lower().split('?')[0].endswith('.svg') else 'png',
            source_url='https://flathub.org/apps/' + app_id if app_id else 'https://flathub.org/',
        ))
        if len(hits) >= _limit(limit):
            break
    return hits


# --- Dashboard Icons -------------------------------------------------------

def search_dashboard(query: str, limit: int = 12) -> list[IconHit]:
    '''Exact-slug lookup in homarr-labs/dashboard-icons (PNG + SVG).'''
    query = _clean_query(query)
    if len(query) < 2:
        return []
    candidates = []
    for slug in _slug_candidates(query):
        for ext in ('png', 'svg'):
            candidates.append((slug, ext, f'{DASHBOARD_ICONS_BASE}/{ext}/{slug}.{ext}'))
    from concurrent.futures import ThreadPoolExecutor
    with ThreadPoolExecutor(max_workers=max(1, len(candidates))) as pool:
        found = list(pool.map(lambda c: _url_exists(c[2]), candidates))
    hits: list[IconHit] = []
    for (slug, ext, url), exists in zip(candidates, found):
        if not exists:
            continue
        hits.append(IconHit(
            provider='dashboard',
            title=slug.replace('-', ' ').title(),
            subtitle='Dashboard Icons · ' + ext.upper(),
            preview_url=url,
            download_url=url,
            ext=ext,
            source_url='https://github.com/homarr-labs/dashboard-icons',
        ))
    return hits[:_limit(limit)]


# --- Wikimedia Commons -----------------------------------------------------

def search_wikimedia(query: str, limit: int = 12) -> list[IconHit]:
    query = _clean_query(query)
    if len(query) < 2:
        return []
    params = urllib.parse.urlencode({
        'action': 'query', 'format': 'json', 'generator': 'search',
        'gsrsearch': query + ' icon', 'gsrnamespace': 6,
        'gsrlimit': _limit(limit) * 2, 'prop': 'imageinfo',
        'iiprop': 'url|size|mime', 'iiurlwidth': 256,
    })
    data = _get_json(WIKIMEDIA_API_URL + '?' + params, timeout=12.0)
    if not isinstance(data, dict):
        return []
    pages = ((data.get('query') or {}).get('pages') or {}).values()
    hits: list[IconHit] = []
    for page in sorted(pages, key=lambda p: p.get('index', 999)):
        if not isinstance(page, dict):
            continue
        title = str(page.get('title') or '').removeprefix('File:').strip()
        infos = page.get('imageinfo') or []
        if not title or not infos or not _title_matches(query, title):
            continue
        info = infos[0]
        mime = str(info.get('mime') or '')
        width, height = int(info.get('width') or 0), int(info.get('height') or 0)
        if mime not in ('image/png', 'image/svg+xml') or width < 128 or height < 128:
            continue
        if not 0.5 <= width / max(height, 1) <= 2.0:
            continue
        download = str(info.get('url') or '').split('?')[0]
        preview = str(info.get('thumburl') or download).split('?')[0]
        if not download:
            continue
        hits.append(IconHit(
            provider='wikimedia',
            title=re.sub(r'\.(png|svg)$', '', title, flags=re.I).replace('_', ' '),
            subtitle=f'Wikimedia Commons · {width}×{height}',
            preview_url=preview,
            download_url=download,
            ext='svg' if mime == 'image/svg+xml' else 'png',
            source_url=str(info.get('descriptionurl') or ''),
        ))
        if len(hits) >= _limit(limit):
            break
    return hits


# --- Openverse -------------------------------------------------------------

def search_openverse(query: str, limit: int = 12) -> list[IconHit]:
    query = _clean_query(query)
    if len(query) < 2:
        return []
    params = urllib.parse.urlencode({
        'q': query + ' icon', 'page_size': _limit(limit) * 2,
        'license_type': 'all', 'filter_dead': 'false',
    })
    data = _get_json(OPENVERSE_SEARCH_URL + '?' + params, timeout=12.0)
    if not isinstance(data, dict):
        return []
    hits: list[IconHit] = []
    for item in data.get('results') or []:
        if not isinstance(item, dict):
            continue
        title = str(item.get('title') or '').strip()
        url = str(item.get('url') or '').strip()
        filetype = str(item.get('filetype') or '').lower()
        width = int(item.get('width') or 0)
        if not title or not url.startswith('http') or filetype not in ('png', 'svg'):
            continue
        if width and width < 128:
            continue
        if not _title_matches(query, title):
            continue
        license_name = str(item.get('license') or '').upper()
        hits.append(IconHit(
            provider='openverse',
            title=title,
            subtitle='Openverse' + (' · ' + license_name if license_name else ''),
            preview_url=str(item.get('thumbnail') or url),
            download_url=url,
            ext=filetype,
            source_url=str(item.get('foreign_landing_url') or ''),
        ))
        if len(hits) >= _limit(limit):
            break
    return hits


# --- Simple Icons ----------------------------------------------------------

def search_simpleicons(query: str, limit: int = 12) -> list[IconHit]:
    query = _clean_query(query)
    if len(query) < 2:
        return []
    wanted = query.lower()
    wanted_slug = re.sub(r'[^a-z0-9]+', '', wanted)
    scored = []
    for item in _get_catalog('simple-icons', SIMPLE_ICONS_CATALOG_URL):
        if not isinstance(item, dict):
            continue
        title = str(item.get('title') or '')
        slug = str(item.get('slug') or '')
        aliases = ((item.get('aliases') or {}).get('aka') or [])
        names = [title.lower(), slug] + [str(a).lower() for a in aliases]
        if wanted in names or wanted_slug == slug:
            score = 0
        elif any(n.startswith(wanted) for n in names):
            score = 1
        elif any(wanted in n for n in names):
            score = 2
        else:
            continue
        if title and slug:
            scored.append((score, title, slug, str(item.get('hex') or '')))
    scored.sort(key=lambda s: (s[0], s[1].lower()))
    return [IconHit(
        provider='simpleicons',
        title=title,
        subtitle='Simple Icons' + (' · #' + hex_color if hex_color else ''),
        preview_url=f'https://cdn.jsdelivr.net/npm/simple-icons@latest/icons/{slug}.svg',
        download_url=f'https://cdn.jsdelivr.net/npm/simple-icons@latest/icons/{slug}.svg',
        ext='svg',
        source_url='https://simpleicons.org/',
    ) for _score, title, slug, hex_color in scored[:_limit(limit)]]


# --- Devicon ---------------------------------------------------------------

def search_devicon(query: str, limit: int = 12) -> list[IconHit]:
    query = _clean_query(query)
    if len(query) < 2:
        return []
    wanted = re.sub(r'[^a-z0-9]+', '', query.lower())
    scored = []
    for item in _get_catalog('devicon', DEVICON_CATALOG_URL):
        if not isinstance(item, dict):
            continue
        name = str(item.get('name') or '')
        if not name:
            continue
        names = [name] + [str(a) for a in (item.get('altnames') or [])]
        compact = [re.sub(r'[^a-z0-9]+', '', n.lower()) for n in names]
        if wanted in compact:
            score = 0
        elif any(n.startswith(wanted) for n in compact):
            score = 1
        elif any(wanted in n for n in compact):
            score = 2
        else:
            continue
        versions = ((item.get('versions') or {}).get('svg') or [])
        version = next((v for v in ('original', 'plain') if v in versions),
                       versions[0] if versions else None)
        if version:
            scored.append((score, name, version))
    scored.sort(key=lambda s: (s[0], s[1]))
    hits = []
    for _score, name, version in scored[:_limit(limit)]:
        url = f'https://cdn.jsdelivr.net/gh/devicons/devicon@latest/icons/{name}/{name}-{version}.svg'
        hits.append(IconHit(
            provider='devicon',
            title=name.replace('-', ' ').title(),
            subtitle='Devicon · ' + version,
            preview_url=url,
            download_url=url,
            ext='svg',
            source_url='https://devicon.dev/',
        ))
    return hits


# --- Iconify ---------------------------------------------------------------

def _iconify_svg_url(icon_id: str, height: int) -> str | None:
    if ':' not in icon_id:
        return None
    prefix, name = icon_id.split(':', 1)
    if not prefix or not name:
        return None
    safe = urllib.parse.quote(prefix, safe='') + '/' + urllib.parse.quote(name, safe='')
    return 'https://api.iconify.design/' + safe + '.svg?height=' + str(height)


def search_iconify(query: str, limit: int = 12) -> list[IconHit]:
    query = _clean_query(query)
    if len(query) < 2:
        return []
    params = urllib.parse.urlencode({'query': query, 'limit': _limit(limit)})
    # Shorter timeout than Apple: Iconify is a fallback and may be
    # unreachable on some networks — don't make the user wait for it.
    data = _get_json(ICONIFY_SEARCH_URL + '?' + params, timeout=8.0)
    if not isinstance(data, dict):
        return []
    hits: list[IconHit] = []
    for icon_id in data.get('icons') or []:
        if not isinstance(icon_id, str):
            continue
        preview = _iconify_svg_url(icon_id, 128)
        download = _iconify_svg_url(icon_id, 512)
        if preview is None or download is None:
            continue
        prefix, name = icon_id.split(':', 1)
        hits.append(IconHit(
            provider='iconify',
            title=name.replace('-', ' ').replace('_', ' ').strip().title() or name,
            subtitle=prefix,
            preview_url=preview,
            download_url=download,
            ext='svg',
            source_url='https://iconify.design/',
        ))
    return hits



def search_ios(query, limit=12):
    return search_apple(query, limit, ios=True)


def _by_slug(query, provider, base, ext):
    if len(query.strip()) < 2:
        return []
    for slug in _slug_candidates(query):
        url = f'{base}/{slug}.{ext}'
        if _url_exists(url, timeout=4):
            return [IconHit(provider, query, PROVIDER_LABELS[provider], url, url, ext)]
    return []


def search_selfhst(query, limit=12):
    return _by_slug(query, 'selfhst', 'https://cdn.jsdelivr.net/gh/selfhst/icons@main/png', 'png')


def search_papirus(query, limit=12):
    return _by_slug(query, 'papirus',
                    'https://raw.githubusercontent.com/PapirusDevelopmentTeam/papirus-icon-theme/master/Papirus/64x64/apps',
                    'svg')


def parse_profile(page, author):
    """Read the public profile's server-rendered list, never execute page scripts."""
    match = re.search(r'<script[^>]+id="__NUXT_DATA__"[^>]*>(.*?)</script>', page, re.S)
    if not match:
        return []
    data = json.loads(match[1])
    icons = []
    for row in data:
        if not isinstance(row, dict) or 'highResPngUrl' not in row:
            continue
        try:
            if data[row['usersName']].lower() != author or not data[row['approved']] or data[row['isHidden']]:
                continue
            title, low, high = (data[row[k]] for k in ('appName', 'lowResPngUrl', 'highResPngUrl'))
            if not all(isinstance(s, str) and s for s in (title, low, high)):
                continue
            if all(re.fullmatch(r'https://[a-z0-9.-]+\.macosicons\.com/[^\s]+', url) for url in (low, high)):
                icons.append((title, low, high))
        except (IndexError, KeyError, TypeError, AttributeError):
            continue
    return icons


def profile_name(query):
    match = re.fullmatch(r'(?:https://(?:www\.)?macosicons\.com/u/|@)([\w.-]{1,60})/?', query.strip(), re.I)
    return match[1].lower() if match else ''


def authors():
    return {name: len(pack) for name, pack in AUTHOR_PACKS.items()}


def author_pack(author):
    author = author.casefold()
    if not re.fullmatch(r'[\w.-]{1,60}', author):
        return []
    page = 'https://macosicons.com/u/' + author
    icons = AUTHOR_PACKS.get(author, [])
    if not icons:
        try:
            with urllib.request.urlopen(_request(page, 10), timeout=10) as response:
                icons = parse_profile(response.read(4_000_000).decode(), author)
        except (OSError, ValueError):
            return []
    return [IconHit('macosicons', name, '@' + author, low, high, Path(high).suffix.lower()[1:], page)
            for name, low, high in icons]


def search_macosicons(query, limit=12):
    """Prefer exact titles and show different authors before more variants."""
    key = _clean_query(query).casefold()
    if len(key) < 2:
        return []
    matches = []
    for author in AUTHOR_PACKS:
        for hit in author_pack(author):
            title = hit.title.casefold()
            if key in title or title in key.split():
                matches.append(hit)
    matches.sort(key=lambda hit: hit.title.casefold() != key)
    first, variants, seen = [], [], set()
    for hit in matches:
        (variants if hit.subtitle in seen else first).append(hit)
        seen.add(hit.subtitle)
    return (first + variants)[:_limit(limit)]


# --- All providers ---------------------------------------------------------

def search_all(query: str, limit_per_source: int = 12) -> list[IconHit]:
    '''Search every provider in parallel; one failing never breaks the others.

    Parallel matters: an unreachable provider (e.g. Iconify behind zapret)
    would otherwise add its whole timeout to every search. Results keep
    provider order (best sources first) and are deduped by download URL.'''
    from concurrent.futures import ThreadPoolExecutor
    author = profile_name(query)
    if author:
        return author_pack(author)
    searches = [search_macosicons, search_ios, search_papirus, search_selfhst, search_apple, search_snapcraft, search_flathub,
                search_dashboard, search_wikimedia, search_openverse,
                search_simpleicons, search_devicon, search_iconify]
    hits: list[IconHit] = []
    seen: set[str] = set()
    with ThreadPoolExecutor(max_workers=len(searches)) as pool:
        futures = [pool.submit(search, query, limit_per_source) for search in searches]
        for future in futures:
            try:
                found = future.result()
            except Exception:
                continue
            for hit in found:
                if hit.download_url in seen:
                    continue
                seen.add(hit.download_url)
                hits.append(hit)
    return hits


def download_hit(hit: IconHit, timeout: float = 30.0) -> Path | None:
    '''Download a hit's full icon into the cache; None on any failure.'''
    try:
        return core.download_url(hit.download_url, timeout=timeout)
    except (OSError, ValueError):
        return None
