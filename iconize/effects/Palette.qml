pragma Singleton
import QtQuick
import Quickshell
import Quickshell.Io

Singleton {
    id: root
    property var config: ({})
    readonly property var settings: config.palette || ({})

    // Shima normally resolves DesktopEntries through its own icon theme
    // service. Explicit Iconize overrides should also win on a cache hit.
    function dockIcon(appId: string): string {
        const key = String(appId || "").toLowerCase().replace(/\.desktop$/, "")
        const overrides = config.overrides || {}
        if (!key) return ""
        for (const id of Object.keys(overrides)) {
            if (id.toLowerCase().replace(/\.desktop$/, "") !== key) continue
            const value = overrides[id]
            if (typeof value !== "string") return ""
            return value.startsWith("/") ? "file://" + value.split("/").map(encodeURIComponent).join("/") : value
        }
        return ""
    }
    function dockSource(appId: string): string {
        const icon = dockIcon(appId)
        if (!icon || icon.startsWith("file://")) return icon
        return Quickshell.iconPath(icon, true)
    }

    readonly property bool dockEnabled: settings.dock === true
    readonly property bool panelEnabled: settings.panel === true
    readonly property bool trayEnabled: settings.tray === true
    property string wallpaperAccent: ""
    readonly property var colors: {
        const saved = settings.colors
        const manual = Array.isArray(saved) && saved.length >= 2 && saved.length <= 5
            && saved.every(c => typeof c === "string" && /^#[0-9a-f]{6}$/i.test(c))
            ? saved : ["#000000", "#ffffff"]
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
                const parsed = JSON.parse(text())
                const primary = parsed ? parsed.primary : ""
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
        printErrors: false
        path: (Quickshell.env("XDG_CONFIG_HOME") || Quickshell.env("HOME") + "/.config") + "/iconize/config.json"
        watchChanges: true
        onFileChanged: reload()
        onLoaded: {
            try { root.config = JSON.parse(text()) || {} }
            catch (e) { console.warn("Iconize: invalid palette configuration") }
        }
        onLoadFailed: root.config = ({})
    }
}
