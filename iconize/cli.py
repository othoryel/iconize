'''Command line interface for Iconize.'''
from __future__ import annotations

import argparse
import sys

from . import __version__, core, palette, providers, tray


def build_parser():
    parser = argparse.ArgumentParser(prog='iconize', description='Give any Linux app its own icon.')
    parser.add_argument('--version', action='version', version='Iconize ' + __version__)
    sub = parser.add_subparsers(dest='command')
    sub.add_parser('gui', help='open the graphical interface (default)')
    sub.add_parser('list', help='list installed apps and their icons')
    sub.add_parser('doctor', help='check tray integration health')
    tray_cmd = sub.add_parser('tray', help='tray icon integration')
    tray_sub = tray_cmd.add_subparsers(dest='tray_command')
    tray_sub.add_parser('status', help='show tray backend and health')
    tray_sub.add_parser('list', help='list live tray items')
    tray_sub.add_parser('heal', help='repair tray integration after a system update')
    tray_set = tray_sub.add_parser('set', help='set a custom tray icon')
    tray_set.add_argument('app_id', help='tray id, e.g. steam or discord')
    tray_set.add_argument('icon', help='icon theme name or path to an image file')
    tray_set.add_argument('--scale', type=float, default=1.0, help='icon scale, 0.5 to 3.0')
    tray_set.add_argument('--name', default='', help='display name for alias matching')
    tray_reset = tray_sub.add_parser('reset', help='remove a custom tray icon')
    tray_reset.add_argument('app_id')
    search_cmd = sub.add_parser('search', help='search online icons or @author')
    search_cmd.add_argument('query', nargs='+', help='app name to search for')
    search_cmd.add_argument('--limit', type=int, default=12, help='max hits per source')
    set_cmd = sub.add_parser('set', help='set a custom icon for an app')
    set_cmd.add_argument('app_id', help='desktop id, e.g. zen or org.mozilla.zen')
    set_cmd.add_argument('icon', help='icon theme name or path to an image file')
    set_cmd.add_argument('--scale', type=float, default=1.0, help='icon scale, 0.5 to 3.0 (center crop above 2.0)')
    reset_cmd = sub.add_parser('reset', help='remove the custom icon of one app')
    reset_cmd.add_argument('app_id')
    sub.add_parser('reset-all', help='remove every custom icon')
    sub.add_parser('sync', help='rewrite managed .desktop entries from the config')
    import_cmd = sub.add_parser('import-shima', help='import overrides from a Shima/Ryoku shell.json')
    import_cmd.add_argument('path', nargs='?', default=None)
    return parser


def _print_status(status):
    print('backend: ' + str(status['backend'] or 'none'))
    print('desktop: ' + str(status['desktop']))
    print('supported: ' + ('yes' if status['supported'] else 'no'))
    print('connected: ' + ('yes' if status['connected'] else 'no'))
    if status['backend'] == 'ryoku':
        print('overlay: ' + status['overlay'])
        print('overlay installed: ' + ('yes' if status['overlay_installed'] else 'no'))
        print('stale: ' + ('yes' if status['stale'] else 'no'))
        print('conflict: ' + ('yes' if status['conflict'] else 'no'))
    if status['error']:
        print('error: ' + status['error'])
    healthy = bool(status['supported'] and status['connected']
                   and not status['stale'] and not status['conflict'])
    if not healthy and status['backend'] == 'ryoku' and not status['conflict']:
        print('hint: run iconize tray heal')
    return healthy


def _tray_identity(app_id, name=''):
    config = core.load_config()
    wanted = app_id.casefold()
    try:
        apps = tray.live_apps(tray.current_items(), config)
    except (OSError, RuntimeError, ValueError):
        apps = []
    for app in apps:
        if app.app_id.casefold() == wanted:
            return app.app_id, name or app.name
    for key in core.tray_settings(config)['overrides']:
        if key.casefold() == wanted:
            return key, name or key
    return app_id, name or app_id


def main(argv=None):
    args = build_parser().parse_args(argv)
    command = args.command or 'gui'
    try:
        if command == 'gui':
            from .gui import run_gui
            return run_gui()
        if command == 'doctor':
            healthy = _print_status(tray.status())
            try:
                items = tray.current_items()
            except Exception as exc:
                print('tray items: unavailable (' + str(exc) + ')')
                return 1
            style = palette.settings(core.load_config())
            for key, (_, path) in palette.TARGETS.items():
                available = palette.available(path)
                print('palette ' + key + ': ' + ('on' if style[key] else 'off')
                      + ('' if available else ' (unavailable)'))
            print('tray items: ' + str(len(items)))
            for app in tray.live_apps(items, core.load_config()):
                print(app.app_id + chr(9) + app.name + chr(9) + app.capability)
            return 0 if healthy else 1
        if command == 'tray':
            action = args.tray_command or 'status'
            if action == 'status':
                return 0 if _print_status(tray.status()) else 1
            if action == 'list':
                for app in tray.live_apps(tray.current_items(), core.load_config()):
                    print(app.app_id + chr(9) + app.name + chr(9) + app.capability + chr(9) + app.icon)
                return 0
            if action == 'heal':
                changed = tray.heal()
                print('tray integration healed' if changed else 'tray integration already healthy')
                return 0
            if action == 'set':
                key, name = _tray_identity(args.app_id, args.name)
                prepared = core.set_tray(key, args.icon, args.scale, tray.aliases(key, name))
                tray.install()
                print('set tray ' + key + ' -> ' + prepared)
                return 0
            if action == 'reset':
                key, _ = _tray_identity(args.app_id)
                core.reset_tray(key)
                tray.install()
                print('reset tray ' + key)
                return 0
        if command == 'list':
            config = core.load_config()
            for app in core.list_apps():
                custom = core.config_value(config['overrides'], app.app_id, '')
                print(app.app_id + chr(9) + app.name + chr(9) + app.original_icon + (chr(9) + 'custom: ' + custom if custom else ''))
            return 0
        if command == 'search':
            hits = providers.search_all(' '.join(args.query), args.limit)
            if not hits:
                print('nothing found (a source may be unreachable)')
                return 1
            for hit in hits:
                print(hit.provider + chr(9) + hit.title + chr(9) + hit.subtitle + chr(9) + hit.download_url)
            return 0
        if command == 'set':
            prepared = core.set_override(args.app_id, args.icon, args.scale)
            palette.ensure_dock()
            print('set ' + args.app_id + ' -> ' + prepared)
            return 0
        if command == 'reset':
            core.reset_override(args.app_id)
            print('reset ' + args.app_id)
            return 0
        if command == 'reset-all':
            core.reset_all()
            print('all custom icons removed')
            return 0
        if command == 'sync':
            errors = core.sync()
            for error in errors:
                print('warning: ' + error, file=sys.stderr)
            if errors:
                return 1
            print('sync done')
            return 0
        if command == 'import-shima':
            count = core.import_shima(args.path)
            print('imported ' + str(count) + ' override(s) from Shima')
            return 0
    except (OSError, ValueError, RuntimeError) as exc:
        print('error: ' + str(exc), file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
