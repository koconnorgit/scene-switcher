// Selection mode, with a panel that lists what is selected.
//
// Stays loaded until the caller unloads it. Every window the user activates
// (by clicking it, its taskbar entry or its hover preview) is toggled in or
// out of the selection, reported over D-Bus, and shown in the panel.
// `select.js` is the same logic without the panel, used if this fails to load.
import QtQuick
import QtQuick.Layouts
import org.kde.plasma.core as PlasmaCore
import org.kde.kirigami as Kirigami
import org.kde.kwin

// The same kind of window KWin's own on-screen displays use. Its size is
// bound to its contents, so it follows the list as rows come and go.
// (PlasmaCore.Dialog was tried first: it grew for the first row and never again.)
PlasmaCore.Window {
    id: panel
    visible: true
    // Also how the panel's own window is told apart from the user's windows.
    title: "scene-switcher-selection"
    flags: Qt.X11BypassWindowManagerHint | Qt.FramelessWindowHint | Qt.WindowDoesNotAcceptFocus
    width: content.implicitWidth + leftPadding + rightPadding
    height: content.implicitHeight + topPadding + bottomPadding
    // The panel resizes in steps as rows come and go; placing it during one of
    // them would re-apply a size it is about to leave, so wait until it settles.
    onHeightChanged: placer.restart()

    mainItem: Item {
        id: content
        readonly property var cfg: JSON.parse(__PAYLOAD__)
        property var selected: ({})
        property var wasMinimized: ({})
        // Set while we change focus or minimize ourselves: KWin answers those
        // by activating some other window, which is not the user picking it.
        property bool busy: false

        implicitWidth: Kirigami.Units.gridUnit * 24
        implicitHeight: column.implicitHeight

        DBusCall {
            id: bus
            service: "__SERVICE__"
            path: "/Callback"
            dbusInterface: "io.github.sceneswitcher.Callback"
            method: "Event"
        }

        function send(o) {
            bus.arguments = [JSON.stringify(o)];
            bus.call();
        }

        function isPanel(w) {
            return w.caption === panel.title;
        }

        function find(id) {
            return Workspace.windows.find(w => w.internalId.toString() === id);
        }

        // What to call a selected window in the list.
        function describe(w) {
            const browser = cfg.browser_pids.indexOf(w.pid) !== -1;
            if (w.caption === cfg.pip_title) {
                const tab = cfg.pip_names[w.internalId.toString()];
                return { title: tab ? "Popped-out video: " + tab : "Popped-out video",
                         detail: browser ? "stored through its tab" : w.resourceClass };
            }
            let detail = w.resourceClass;
            if (browser) detail += " · with its playing tabs";
            if (wasMinimized[w.internalId.toString()]) detail += " · minimized";
            return { title: w.caption || w.resourceClass, detail: detail };
        }

        // The list is changed one row at a time. Rebuilding it (clear, then
        // append everything) resizes the panel several times in one go, and
        // the panel only kept up with the first of those.
        function addRow(w) {
            const d = describe(w);
            rows.append({ wid: w.internalId.toString(), title: d.title, detail: d.detail });
        }

        function removeRow(id) {
            for (let i = 0; i < rows.count; i++) {
                if (rows.get(i).wid === id) {
                    rows.remove(i);
                    return;
                }
            }
        }

        // Top right of the screen in use, above other windows, out of the taskbar.
        function place() {
            const mine = Workspace.windows.find(isPanel);
            const screen = Workspace.activeScreen;
            if (!mine || !screen) return;
            mine.keepAbove = true;
            mine.skipTaskbar = true;
            mine.skipSwitcher = true;
            mine.skipPager = true;
            // Only ever moved, never sized: the panel sizes itself to its
            // contents, and a size applied from here lands in the middle of
            // that and sticks, cutting the list off.
            const margin = Kirigami.Units.gridUnit * 2;
            panel.x = screen.geometry.x + screen.geometry.width - panel.width - margin;
            panel.y = screen.geometry.y + margin;
        }

        // Windows outside the selection are faded and the selected ones stay
        // solid, so the selection is visible on the windows too.
        function paint(w) {
            if (!w || !w.normalWindow || isPanel(w)) return;
            w.opacity = selected[w.internalId.toString()] ? 1.0 : cfg.dim;
        }

        function toggle(w) {
            if (busy || !w || !w.normalWindow || isPanel(w)) return;
            busy = true;
            try {
                const id = w.internalId.toString();
                selected[id] = !selected[id];
                if (selected[id]) addRow(w); else removeRow(id);
                paint(w);
                // With no window active, the next click on any window, even
                // this one, counts as a fresh activation.
                Workspace.activeWindow = null;
                // Picking a minimized window from the taskbar restores it; put it back.
                if (wasMinimized[id]) w.minimized = true;
                Workspace.activeWindow = null;
                send({ id: id, on: selected[id], class: w.resourceClass, caption: w.caption });
            } finally {
                busy = false;
            }
        }

        Connections {
            target: Workspace
            function onWindowActivated(window) {
                content.toggle(window);
            }
            // A window that opens while picking starts out unselected, so faded.
            function onWindowAdded(window) {
                content.paint(window);
            }
        }

        ListModel {
            id: rows
        }

        ColumnLayout {
            id: column
            // A fixed width, not the parent's: the parent is sized from this
            // column, and following it back would be a loop.
            width: content.implicitWidth
            spacing: Kirigami.Units.smallSpacing

            Kirigami.Heading {
                Layout.fillWidth: true
                level: 3
                elide: Text.ElideRight
                text: content.cfg.title
            }
            Kirigami.Heading {
                Layout.fillWidth: true
                level: 5
                opacity: 0.7
                text: rows.count === 0 ? "Nothing selected" : rows.count + " selected"
            }

            Repeater {
                model: rows
                delegate: ColumnLayout {
                    Layout.fillWidth: true
                    Layout.topMargin: Kirigami.Units.smallSpacing
                    spacing: 0
                    Kirigami.Heading {
                        Layout.fillWidth: true
                        level: 4
                        elide: Text.ElideRight
                        text: "•  " + model.title
                    }
                    Kirigami.Heading {
                        Layout.fillWidth: true
                        Layout.leftMargin: Kirigami.Units.gridUnit
                        level: 5
                        opacity: 0.7
                        elide: Text.ElideRight
                        text: model.detail
                    }
                }
            }

            // One instruction per line, never wrapped: a wrapped line's height
            // depends on a width that depends on this height, and the panel
            // came up one line short.
            Repeater {
                model: content.cfg.hint
                delegate: Kirigami.Heading {
                    Layout.fillWidth: true
                    Layout.topMargin: index === 0 ? Kirigami.Units.largeSpacing : 0
                    level: 5
                    opacity: 0.7
                    elide: Text.ElideRight
                    text: modelData
                }
            }
        }

        // Also covers startup: the panel's window exists a moment after the component does.
        Timer {
            id: placer
            interval: 120
            running: true
            onTriggered: content.place()
        }

        Component.onCompleted: {
            cfg.minimized.forEach(id => { wasMinimized[id] = true; });
            for (const id of cfg.selected) {
                const w = find(id);
                if (!w) continue;
                selected[id] = true;
                addRow(w);
            }
            Workspace.windows.forEach(paint);
            busy = true;
            Workspace.activeWindow = null;
            busy = false;
            send({ ready: true });
        }
    }
}
