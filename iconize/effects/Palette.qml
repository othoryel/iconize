pragma Singleton
import QtQuick
import Quickshell
import Quickshell.Io

Singleton {
    id: root
    property var settings: ({})
    readonly property bool dockEnabled: settings.dock === true
    readonly property bool panelEnabled: settings.panel === true
    readonly property bool trayEnabled: settings.tray === true
    property string wallpaperAccent: ""
    readonly property var colors: {
        const manual = settings.colors || ["#000000", "#ffffff"]
        if (settings.wallpaper !== true || !wallpaperAccent) return manual
        return [wallpaperAccent, ...manual.slice(1)]
    }

    // Ryoku publishes its wallpaper-derived Material roles here even when
    // Iconize is closed. Keep the saved swatches independent of this file.
    FileView {
        id: wallpaper
        path: (Quickshell.env("XDG_CACHE_HOME") || Quickshell.env("HOME") + "/.cache") + "/ryoku/colors.json"
        watchChanges: true
        printErrors: false
        onFileChanged: reload()
        onLoaded: {
            try {
                const primary = JSON.parse(text())?.primary
                root.wallpaperAccent = typeof primary === "string" && /^#[0-9a-f]{6}$/i.test(primary)
                    ? primary.toUpperCase() : ""
            } catch (e) { root.wallpaperAccent = "" }
        }
        onLoadFailed: root.wallpaperAccent = ""
    }

    // A file that did not exist at login cannot yet emit change events.
    Timer {
        interval: 2000
        repeat: true
        running: root.settings.wallpaper === true && !root.wallpaperAccent
        onTriggered: wallpaper.reload()
    }

    FileView {
        path: (Quickshell.env("XDG_CONFIG_HOME") || Quickshell.env("HOME") + "/.config") + "/iconize/config.json"
        watchChanges: true
        onFileChanged: reload()
        onLoaded: {
            try { root.settings = JSON.parse(text()).palette || {} }
            catch (e) { console.warn("Iconize: invalid palette configuration") }
        }
        onLoadFailed: root.settings = ({})
    }
}
