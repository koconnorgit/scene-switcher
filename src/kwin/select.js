// Selection mode. Stays loaded until the caller unloads it. Every window the
// user activates (by clicking it, its taskbar entry or its hover preview) is
// toggled in or out of the selection and reported over D-Bus.
(function () {
    function send(o) {
        callDBus("__SERVICE__", "/Callback", "io.github.sceneswitcher.Callback", "Event", JSON.stringify(o));
    }
    const p = JSON.parse(__PAYLOAD__);
    const selected = {};
    const wasMinimized = {};
    p.selected.forEach(id => { selected[id] = true; });
    p.minimized.forEach(id => { wasMinimized[id] = true; });

    // Selected windows are dimmed so the selection is visible on screen.
    workspace.windowList().forEach(w => {
        if (selected[w.internalId.toString()]) w.opacity = p.dim;
    });

    // Set while we change focus or minimize ourselves: KWin answers those by
    // activating some other window, which is not the user picking it.
    let busy = false;
    workspace.windowActivated.connect(function (w) {
        if (busy || !w || !w.normalWindow) return;
        busy = true;
        try {
            const id = w.internalId.toString();
            selected[id] = !selected[id];
            w.opacity = selected[id] ? p.dim : 1.0;
            // With no window active, the next click on any window, even this
            // one, counts as a fresh activation.
            workspace.activeWindow = null;
            // Picking a minimized window from the taskbar restores it; put it back.
            if (wasMinimized[id]) w.minimized = true;
            workspace.activeWindow = null;
            send({ id: id, on: selected[id], class: w.resourceClass, caption: w.caption });
        } finally {
            busy = false;
        }
    });

    workspace.activeWindow = null;
    send({ ready: true });
})();
