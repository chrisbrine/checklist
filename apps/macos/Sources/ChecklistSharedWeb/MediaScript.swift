/// The part of the adapter that belongs to Media review. Version 1 of the port is consumed by the shared media
/// controls. Strip means selection reports only.
enum MediaScript {
    static let source = """
        const project = capabilities.start.project;
        async function frames(target) {
          const {projectSelector, mediaPaths} = await import("checklist-app://localhost/routes.js");
          const path = mediaPaths.original({selector: projectSelector(target.project_id), round: target.round_id,
            item: target.item_id, target: target.target_id, reference: target.reference_id,
            version: target.version, sha256: target.sha256});
          const {handle} = await request("openOriginal", {path});
          const frames = [];
          let width, height, time = 0, budget = 48 * 1024 * 1024;
          try {
            for (let i = 0; i < 120; i++) {
              const next = await request("frame", {handle, timeUs: String(time)});
              if (next.end && frames.length) return {width, height, frames};
              width ??= next.width;
              height ??= next.height;
              const bytes = next.stride * height;
              budget -= bytes;
              if (budget < 0 || next.width !== width || next.height !== height || next.stride !== 4 * width ||
                  next.durationUs < 1 || next.timeUs + next.durationUs <= time) throw Error("Unsupported frame");
              const rgba = Uint8ClampedArray.from(atob(next.bytes), c => c.charCodeAt(0));
              if (rgba.length !== bytes) throw Error("Invalid frame");
              frames.push(rgba);
              time = next.timeUs + next.durationUs;
            }
            throw Error("Clip too long");
          } finally { await request("release", {handle}); }
        }
        const forms = {
          native_page: ["round_id", "item_id"],
          round_sheet: ["sheet", "round_id", "item_id"],
          closer_look: ["round_id", "item_id", "target_id", "reference_id"],
          frames: ["round_id", "item_id", "target_id", "reference_id", "version", "sha256"],
          deselect: [],
          place: ["place"],
          selection: ["round_id", "item_id", "target_id", "revision"]
        };
        const portRequest = async (kind, args) => {
          if (!Object.hasOwn(forms, kind) || args?.project_id !== project) throw Error("Unknown request");
          const names = forms[kind];
          if (Object.keys(args).some(k => k !== "project_id" && !names.includes(k))) throw Error("Unknown field");
          const nullable = kind === "closer_look" ? ["reference_id"] : ["item_id", "round_id"];
          for (const name of names) {
            const value = args[name];
            if (value === null && nullable.includes(name)) continue;
            if (typeof value !== "string" || !value) throw Error("Invalid field");
          }
          const ids = {round: args.round_id ?? "", item: args.item_id ?? ""};
          switch (kind) {
            case "native_page": return !ids.round && !ids.item ? request("native") : request("navigate", ids);
            case "round_sheet": return request("sheet", {...ids, sheet: args.sheet});
            case "closer_look": return request("inspect", {...ids, target: args.target_id, reference: args.reference_id ?? ""});
            case "deselect": return request("deselect");
            case "place": return request("place", {place: args.place});
            case "selection": return request("proposal", {...ids, target: args.target_id, revision: args.revision});
            case "frames": return frames(args);
          }
        };
        Object.defineProperty(window, "__checklistHost", {value: Object.freeze({
          version: 1, modifier: "⌘", capabilities: Object.freeze(capabilities.capabilities),
          place: capabilities.place,
          request: portRequest
        })});
        const find = id => document.getElementById(id);
        const configure = () => {
          document.querySelector(".topbar").style.display = "none";
          find("rail").style.display = "none";
          find("tabs").style.display = "none";
          find("shell").style.gridTemplateColumns = "minmax(0,1fr)";
          find("main").style.gridColumn = "1";
          find("main").setAttribute("aria-label", "Media review");
          find("detail").style.display = "none";
          new MutationObserver(() => {
            const detail = find("shell").dataset.view === "detail";
            find("detail").style.display = detail ? "block" : "none";
            find("main").style.display = detail ? "none" : "block";
          }).observe(find("shell"), {attributes: true, attributeFilter: ["data-view"]});
          find("list").addEventListener("click", e => {
            const button = e.target.closest(".take-head button");
            if (button) void request("select", {item: button.dataset.key});
          });
          // TakeDeck reads the initial preference and remembers explicit playback
          // choices across scrolling. Change its state only when the OS setting changes.
          window.matchMedia("(prefers-reduced-motion: reduce)").addEventListener("change", event => {
            const toggle = document.querySelector('[data-key="takes:pause"]');
            if (!event.matches) return;
            if (toggle?.textContent === "Pause all takes") toggle.click();
            for (const card of document.querySelectorAll('.take-toggle[data-sign="pause"]:not([hidden])')) card.click();
          });
          const offerNative = link => {
            const button = document.createElement("button");
            button.type = "button";
            button.textContent = "Open in Native";
            button.onclick = async () => {
              const item = button.closest(".take-card")?.querySelector(".take-head button")?.dataset.key;
              try {
                if (item) {
                  await request("select", {item});
                  await request("native");
                } else {
                  const parts = new URL(link.href).pathname.split("/");
                  if (parts.length !== 10 || parts[5] !== "media") throw Error("Not a take");
                  const [round, id, target, reference] = parts.slice(6).map(decodeURIComponent);
                  await request("inspect", {round, item: id, target, reference});
                }
              } catch {
                button.textContent = "This take changed. Refresh to try again.";
              }
            };
            link.replaceWith(button);
          };
          // The reviewed browser package uses a new browsing context for downloads.
          // Keep the host closed to popups and offer the same take on the native desk.
          new MutationObserver(changes => {
            for (const change of changes) for (const node of change.addedNodes) {
              if (node.nodeType !== Node.ELEMENT_NODE) continue;
              if (node.matches("a.download")) offerNative(node);
              node.querySelectorAll("a.download").forEach(offerNative);
              for (const note of node.querySelectorAll(".take-fault p, .hint")) {
                if (note.textContent.startsWith("This browser does not show files of this format.") ||
                    note.textContent.startsWith("Download only.")) {
                  note.textContent = "Switch to Native to open this format.";
                }
              }
            }
          }).observe(find("shell"), {childList: true, subtree: true});
          let restored = false;
          new MutationObserver(() => {
            const hint = find("list").querySelector(".hint");
            if (hint?.textContent.startsWith("To decide, open Media review")) {
              hint.textContent = "Read only. Switch to Native to make decisions.";
            }
            if (!restored && capabilities.selection) {
              const key = "request:" + JSON.stringify([project, capabilities.selection]);
              const selected = Array.from(find("list").querySelectorAll(".take-head button")).find(b => b.dataset.key === key);
              if (selected) {
                restored = true;
                selected.setAttribute("aria-current", "true");
                selected.scrollIntoView({block:"nearest"});
              }
            }
          }).observe(find("list"), {childList:true});
        };
        if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", configure, {once:true});
        else configure();
        """
}
