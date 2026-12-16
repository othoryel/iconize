"""Optional Ryoku Iris integration. Keep normal tray icons for unselected apps."""
import os
import shutil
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
        const candidates = [item.id, item.title, item.tooltipTitle];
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


def install():
    path = service()
    if not path.is_file():
        raise ValueError('Не найден трей Ryoku Iris')
    text = path.read_text()
    if connected():
        if 'cfg.trayIcons' not in text:
            core._publish(path, text.replace('const icon = cfg.overrides?.[id];',
                          'const icon = (cfg.trayIcons?.overrides ?? cfg.overrides)?.[id];').encode(),
                          path.stat().st_mode & 0o777)
        return
    if BEGIN in text or text.count(ANCHOR + '\n') != 1 or 'import Quickshell.Io' not in text:
        raise ValueError('Версия TrayService.qml не поддерживается')
    backup = path.with_suffix('.qml.before-iconize')
    if not backup.exists():
        shutil.copy2(path, backup)
    patch = text.replace(ANCHOR + '\n', BLOCK + ANCHOR + '\n' + HOOK)
    core._publish(path, patch.encode(), path.stat().st_mode & 0o777)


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
