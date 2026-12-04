// Activates or closes one window, identified by internalId.
(function () {
    function send(o) {
        callDBus("__SERVICE__", "/Callback", "io.github.sceneswitcher.Callback", "Result", JSON.stringify(o));
    }
    try {
        const p = JSON.parse(__PAYLOAD__);
        const w = workspace.windowList().find(w => w.internalId.toString() === p.id);
        if (!w) {
            send({ ok: false, error: "window no longer exists" });
            return;
        }
        if (p.op === "activate") workspace.activeWindow = w;
        else if (p.op === "close") w.closeWindow();
        send({ ok: true });
    } catch (e) {
        send({ ok: false, error: String(e) });
    }
})();
