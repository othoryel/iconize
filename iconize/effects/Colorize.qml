import QtQuick
import IconizePalette as Iconize

ShaderEffect {
    property variant source
    readonly property color ink0: Iconize.Palette.colors[0]
    readonly property color ink1: Iconize.Palette.colors[1]
    readonly property color ink2: Iconize.Palette.colors[2] || ink1
    readonly property color ink3: Iconize.Palette.colors[3] || ink2
    readonly property color ink4: Iconize.Palette.colors[4] || ink3
    readonly property real intervals: Iconize.Palette.colors.length - 1
    readonly property real discrete: Iconize.Palette.settings.discrete ? 1 : 0
    fragmentShader: Qt.resolvedUrl("palette.frag.qsb")
}
