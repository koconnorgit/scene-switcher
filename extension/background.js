// Bridge between Firefox and desktop apps (scene-switcher, Stream Mixer).
// An app sends {id, op, ...args} over native messaging; we answer {id, ok, result|error}.
// Tab changes are also pushed unprompted as {event, at, ...}; the host passes
// those on to whichever apps subscribed.

const HOST = "scene_switcher";
let port = null;
let retryMs = 2000;

const describe = (t) => ({
  id: t.id,
  window_id: t.windowId,
  url: t.url || "",
  title: t.title || "",
  active: t.active,
  audible: !!t.audible,
  muted: !!(t.mutedInfo && t.mutedInfo.muted),
});

const ops = {
  async list_tabs() {
    return (await browser.tabs.query({})).map(describe);
  },

  async set_muted({ tab_id, muted }) {
    await browser.tabs.update(tab_id, { muted });
  },

  async activate_tab({ tab_id }) {
    await browser.tabs.update(tab_id, { active: true });
  },

  // Bring a tab to the front of its window and tag the window title with a
  // token so the desktop side can tell which OS window it is.
  async focus_tab({ tab_id, token }) {
    const tab = await browser.tabs.get(tab_id);
    const [previous] = await browser.tabs.query({ windowId: tab.windowId, active: true });
    await browser.tabs.update(tab_id, { active: true });
    await browser.windows.update(tab.windowId, { titlePreface: token + " " });
    return { window_id: tab.windowId, previous_tab_id: previous ? previous.id : null };
  },

  // Undo focus_tab: clear the title tag and go back to the tab that was showing.
  async release_window({ window_id, tab_id }) {
    await browser.windows.update(window_id, { titlePreface: "" });
    if (tab_id != null) {
      await browser.tabs.update(tab_id, { active: true }).catch(() => {});
    }
  },
};

// `at` is when the browser reported the change. A tab turning audible lands
// within a few milliseconds of its audio stream starting, which is how a
// listener tells which stream belongs to which tab.
function push(event, extra) {
  if (port) port.postMessage({ event, at: Date.now(), ...extra });
}

browser.tabs.onUpdated.addListener(
  (id, change, tab) => push("tab", { changed: Object.keys(change), tab: describe(tab) }),
  { properties: ["audible", "mutedInfo", "title", "url"] },
);
browser.tabs.onRemoved.addListener((id) => push("tab_removed", { tab_id: id }));

async function onMessage(msg) {
  let reply;
  try {
    const op = ops[msg.op];
    if (!op) throw new Error(`unknown op '${msg.op}'`);
    reply = { id: msg.id, ok: true, result: (await op(msg)) ?? null };
  } catch (e) {
    reply = { id: msg.id, ok: false, error: String((e && e.message) || e) };
  }
  if (port) port.postMessage(reply);
}

function connect() {
  const p = browser.runtime.connectNative(HOST);
  port = p;
  const connectedAt = Date.now();
  p.onMessage.addListener(onMessage);
  p.onDisconnect.addListener(() => {
    if (port === p) port = null;
    // Back off while the desktop app isn't installed; retry quickly after a real session.
    retryMs = Date.now() - connectedAt > 10000 ? 2000 : Math.min(retryMs * 2, 60000);
    setTimeout(connect, retryMs);
  });
}

connect();
