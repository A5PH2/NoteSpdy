// Snippet para insertar dentro del ColumnLayout de `modules/osd/Content.qml`
// en Caelestia (Quickshell), justo encima del control `// Speaker volume`.
// Asegúrate de incluir `import Quickshell` en la cabecera del archivo.

// NoteSpdy quick access (Left click: --quick, Right click: --modal)
StyledRect {
    id: notespdyButton

    implicitWidth: Tokens.sizes.osd.sliderWidth
    implicitHeight: Tokens.sizes.osd.sliderWidth
    radius: Tokens.rounding.full
    color: Colours.layer(Colours.palette.m3surfaceContainer, 2)

    StateLayer {
        id: notespdyState

        acceptedButtons: Qt.LeftButton | Qt.RightButton
        radius: parent.radius

        onClicked: event => {
            const arg = event.button === Qt.RightButton ? "--modal" : "--quick";
            root.screenState.osd = false;
            Quickshell.execDetached([
                "sh",
                "-c",
                "if command -v notespdy >/dev/null 2>&1; then exec notespdy toggle " + arg + "; elif [ -x \"$HOME/.local/bin/notespdy\" ]; then exec \"$HOME/.local/bin/notespdy\" toggle " + arg + "; fi"
            ]);
        }
    }

    MaterialIcon {
        anchors.centerIn: parent
        text: "edit_note"
        color: notespdyState.containsMouse ? Colours.palette.m3primary : Colours.palette.m3onSurface
        font: Tokens.font.icon.medium

        Behavior on color {
            CAnim {}
        }
    }
}
