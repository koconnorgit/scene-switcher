// Ends selection mode: undoes the dimming and puts stacking order, minimized
// windows and keyboard focus back the way they were before it started.
(function () {
    function send(o) {
        callDBus("__SERVICE__", "/Callback", "io.github.sceneswitcher.Callback", "Result", JSON.stringify(o));
    }
    try {
        const p = JSON.parse(__PAYLOAD__);
        const byId = {};
        workspace.windowList().forEach(w => {
            byId[w.internalId.toString()] = w;
            if (w.normalWindow && w.opacity !== 1.0) w.opacity = 1.0;
        });
        p.minimized.forEach(id => { if (byId[id]) byId[id].minimized = true; });
        p.stacking.forEach(id => { if (byId[id] && !byId[id].minimized) workspace.raiseWindow(byId[id]); });
        if (p.active && byId[p.active]) workspace.activeWindow = byId[p.active];
        send({ ok: true });
    } catch (e) {
        send({ ok: false, error: String(e) });
    }
})();
