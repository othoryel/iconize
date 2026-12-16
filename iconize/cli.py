'''Command line interface for Iconize.'''
from __future__ import annotations

import argparse
import sys

from . import __version__, core, providers


def build_parser():
    parser = argparse.ArgumentParser(prog='iconize', description='Give any Linux app its own icon.')
    parser.add_argument('--version', action='version', version='Iconize ' + __version__)
    sub = parser.add_subparsers(dest='command')
    sub.add_parser('gui', help='open the graphical interface (default)')
    sub.add_parser('list', help='list installed apps and their icons')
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


def main(argv=None):
    args = build_parser().parse_args(argv)
    command = args.command or 'gui'
    try:
        if command == 'gui':
            from .gui import run_gui
            return run_gui()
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
