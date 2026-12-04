// Applies saved placement to windows identified by internalId.
// Entries arrive sorted bottom-to-top so raising each in turn rebuilds the stack.
(function () {
    function send(o) {
        callDBus("__SERVICE__", "/Callback", "io.github.sceneswitcher.Callback", "Result", JSON.stringify(o));
    }
    try {
        const entries = JSON.parse(__PAYLOAD__);
        const byId = {};
        workspace.windowList().forEach(w => { byId[w.internalId.toString()] = w; });
        const results = [];
        for (const e of entries) {
            const w = byId[e.id];
            if (!w) {
                results.push({ id: e.id, ok: false, error: "window no longer exists" });
                continue;
            }
            try {
                if (w.fullScreen) w.fullScreen = false;
                if (w.maximizeMode !== 0) w.setMaximize(false, false);
                if (e.on_all_desktops) {
                    w.onAllDesktops = true;
                } else if (e.desktop) {
                    const d = workspace.desktops.find(d => d.id === e.desktop);
                    if (d) w.desktops = [d];
                }
                w.frameGeometry = { x: e.x, y: e.y, width: e.width, height: e.height };
                if (e.maximize_mode) w.setMaximize(!!(e.maximize_mode & 1), !!(e.maximize_mode & 2));
                if (e.fullscreen) w.fullScreen = true;
                w.minimized = e.minimized;
                if (!e.minimized) workspace.raiseWindow(w);
                results.push({ id: e.id, ok: true });
            } catch (err) {
                results.push({ id: e.id, ok: false, error: String(err) });
            }
        }
        send({ ok: true, results: results });
    } catch (e) {
        send({ ok: false, error: String(e) });
    }
})();
