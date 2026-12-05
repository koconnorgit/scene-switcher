// Reports every normal window and every output back to the caller over D-Bus.
(function () {
    function send(o) {
        callDBus("__SERVICE__", "/Callback", "io.github.sceneswitcher.Callback", "Result", JSON.stringify(o));
    }
    try {
        const windows = workspace.windowList()
            // KWin's own windows (our selection panel is one) report no process.
            .filter(w => w.normalWindow && !w.deleted && !(w.pid < 0 && w.resourceClass === ""))
            .map(w => ({
                id: w.internalId.toString(),
                class: w.resourceClass,
                caption: w.caption,
                x: w.frameGeometry.x,
                y: w.frameGeometry.y,
                width: w.frameGeometry.width,
                height: w.frameGeometry.height,
                output: w.output ? w.output.name : null,
                desktop: (!w.onAllDesktops && w.desktops.length) ? w.desktops[0].id : null,
                on_all_desktops: w.onAllDesktops,
                minimized: w.minimized,
                fullscreen: w.fullScreen,
                maximize_mode: w.maximizeMode,
                stacking: w.stackingOrder,
                active: w.active,
                pid: w.pid,
            }));
        const outputs = workspace.screens.map(s => ({
            name: s.name,
            x: s.geometry.x,
            y: s.geometry.y,
            width: s.geometry.width,
            height: s.geometry.height,
        }));
        send({ ok: true, windows: windows, outputs: outputs });
    } catch (e) {
        send({ ok: false, error: String(e) });
    }
})();
