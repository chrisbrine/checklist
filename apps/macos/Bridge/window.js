(() => {
  if (window !== top || location.href.split("#")[0] !== "checklist-app://localhost/index.html") return;
  const send = value => window.webkit?.messageHandlers?.checklistMac?.postMessage(value);
  function actionButton(controls, command) {
    if (command === "inbox" || command === "overview") {
      return document.querySelector('[data-key="nav:' + command + '"]');
    }
    if (command !== "project" && command !== "settings") return null;
    const label = command === "project" ? "New project" : "Settings";
    return [...controls.querySelectorAll("button")].find(node => node.textContent === label);
  }
  window.checklistMacAction = command => {
    if (command === "new" || command === "reopen") {
      return window.checklistDesktop.request("place", {place: "window:" + command});
    }
    if (document.querySelector("dialog[open]")) return false;
    const controls = document.querySelector(".owner-controls:not([hidden])");
    if (!controls) return false;
    if (command === "search" || command === "switch") {
      const key = command === "search" ? "f" : "k";
      document.dispatchEvent(new KeyboardEvent("keydown", {key, metaKey: true}));
      return true;
    }
    const button = actionButton(controls, command);
    if (!button || button.hidden || button.disabled) return false;
    button.click();
    return true;
  };
  window.checklistMacCapture = files => {
    if (!document.querySelector("dialog[open]")) {
      document.dispatchEvent(new KeyboardEvent("keydown", {key: "n", metaKey: true}));
    }
    const form = document.querySelector('dialog[open] form[data-owner="task_create"]');
    if (!form || form.querySelector("fieldset")?.disabled) return false;
    const title = form.querySelector('input[name="title"]');
    title?.focus();
    if (!files.length) return !!title && document.activeElement === title;
    const input = form.querySelector('input[type="file"]');
    if (!input) return false;
    const transfer = new DataTransfer();
    for (const {name, bytes} of files) {
      const data = Uint8Array.from(atob(bytes), c => c.charCodeAt(0));
      transfer.items.add(new File([data], name));
    }
    input.files = transfer.files;
    input.dispatchEvent(new Event("change", {bubbles: true}));
    return true;
  };
  document.addEventListener("click", event => {
    const link = event.target.closest?.("a.download");
    if (!event.isTrusted || !link) return;
    const path = link.getAttribute("href");
    if (!path?.startsWith("/v1/web/projects/") || !path.endsWith("&download=1")) return;
    event.preventDefault();
    send(path);
  }, true);

  // The desktop core reserves an empty range for a verified whole object.
  window.checklistMacDownload = path => window.checklistDesktop.request("downloadBytes", {path, range: ""});

  // Portable exports are verified by the shared web code before save(). Keep
  // the original Blob local and serve bounded chunks only while saving.
  let activeExport;
  window.checklistDesktopExport = (link, data) => {
    link.addEventListener("click", event => {
      if (!event.isTrusted || !(data instanceof Blob)) return;
      event.preventDefault();
      if (activeExport) return;
      activeExport = data;
      send({name: link.download, size: data.size});
    });
  };
  window.checklistMacChunk = async (offset, length) => {
    if (!activeExport || !Number.isSafeInteger(offset) || offset < 0 ||
        !Number.isSafeInteger(length) || length < 1 || length > 262144) return null;
    const bytes = new Uint8Array(await activeExport.slice(offset, offset + length).arrayBuffer());
    const parts = [];
    for (let i = 0; i < bytes.length; i += 8192) {
      parts.push(String.fromCharCode(...bytes.subarray(i, i + 8192)));
    }
    return btoa(parts.join(""));
  };
  window.checklistMacFinish = () => { activeExport = null; };

  let generation = 0;
  async function badge() {
    const active = ++generation;
    const inbox = document.querySelector('[data-key="nav:inbox"]');
    if (!inbox || !window.checklistDesktop) return send(0);
    const requests = Number(inbox.querySelector(".owner-count")?.textContent ?? 0);
    let tickets = 0;
    try {
      // Keep the exact owner ticket filter from needs-you-reads.js. The release
      // bundles that source into a chunk, so it is not a separately loadable URL.
      const ownTickets = btoa(JSON.stringify({view: {
        group_by: "status", order_by: "manual", planned_assignee: "human",
        status_filter: "all", surface: "tickets", tag_filter: "all",
      }})).replace(/=+$/, "").replaceAll("+", "-").replaceAll("/", "_");
      const path = "/v1/tickets?limit=1&filter=" + ownTickets + "&facets=none";
      const reply = await window.checklistDesktop.request("read", {path, validator: ""});
      tickets = JSON.parse(reply.body).data.tickets_page.human_task_count;
    } catch { /* The request count remains available during reconnect. */ }
    if (generation === active) send(Math.min(100, requests + tickets));
  }
  let timer;
  const schedule = () => {
    clearTimeout(timer);
    timer = setTimeout(badge, 200);
  };
  addEventListener("checklistChange", schedule);
  addEventListener("DOMContentLoaded", () => {
    send("ready");
    new MutationObserver(changes => {
      if (changes.some(record => record.target.closest?.('[data-key="nav:inbox"]') ||
          [...record.addedNodes, ...record.removedNodes].some(n => n.matches?.('[data-key="nav:inbox"]')))) schedule();
    }).observe(document.body, {childList: true, subtree: true});
    schedule();
  });
})();
