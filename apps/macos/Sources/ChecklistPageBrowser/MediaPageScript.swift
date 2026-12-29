/// The part of the adapter that belongs to Media review. Version 1 of the port is consumed by the shared media
/// controls. Strip means selection reports only.
package enum MediaPageScript {
    package static let source = """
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
              const res = await fetch(`checklist-app://localhost/_desktop/frame/${encodeURIComponent(handle)}?timeUs=${time}`);
              if (res.status === 204 && frames.length) return {width, height, frames};
              if (res.status !== 200) throw Error("Unsupported frame");
              const w = Number(res.headers.get("X-Checklist-Width")), h = Number(res.headers.get("X-Checklist-Height"));
              const stride = Number(res.headers.get("X-Checklist-Stride"));
              const timeUs = Number(res.headers.get("X-Checklist-Time-Us")), durationUs = Number(res.headers.get("X-Checklist-Duration-Us"));
              width ??= w;
              height ??= h;
              const bytes = stride * h;
              budget -= bytes;
              if (budget < 0 || w !== width || h !== height || stride !== 4 * width ||
                  durationUs < 1 || timeUs + durationUs <= time) throw Error("Unsupported frame");
              const rgba = new Uint8ClampedArray(await res.arrayBuffer());
              if (rgba.length !== bytes) throw Error("Invalid frame");
              frames.push(rgba);
              time = timeUs + durationUs;
            }
            throw Error("Clip too long");
          } finally { await request("release", {handle}); }
        }
        const forms = {
          open_ticket: ["task_id"],
          round_sheet: ["sheet", "round_id", "item_id"],
          closer_look: ["round_id", "item_id", "target_id", "reference_id"],
          frames: ["round_id", "item_id", "target_id", "reference_id", "version", "sha256"],
          deselect: [],
          sight: ["round_id", "item_id", "target_id", "state", "next", "heard"],
          place: ["place"],
          selection: ["round_id", "item_id", "target_id", "revision"]
        };
        const portRequest = async (kind, args) => {
          if (!Object.hasOwn(forms, kind) || args?.project_id !== project) throw Error("Unknown request");
          const names = forms[kind];
          if (Object.keys(args).some(k => k !== "project_id" && !names.includes(k))) throw Error("Unknown field");
          const nullable = {closer_look: ["reference_id"], sight: ["next"]}[kind] ?? ["item_id", "round_id"];
          for (const name of names) {
            const value = args[name];
            if (value === null && nullable.includes(name)) continue;
            if (typeof value !== "string" || !value) throw Error("Invalid field");
          }
          const ids = {round: args.round_id ?? "", item: args.item_id ?? ""};
          switch (kind) {
            case "open_ticket": return request(kind, {project_id: project, task_id: args.task_id});
            case "round_sheet": return request("sheet", {...ids, sheet: args.sheet});
            case "closer_look": return request("inspect", {...ids, target: args.target_id, reference: args.reference_id ?? ""});
            case "deselect": return request("deselect");
            case "sight": return request("sight", {...ids, target: args.target_id, state: args.state, next: args.next ?? "", heard: args.heard});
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
          // The mark that the page sets itself later. Its rules (media.css) alone decide the layout, also that of Details.
          document.documentElement.dataset.chrome = "host";
          find("main").setAttribute("aria-label", "Media review");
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
          // Popups stay closed. The host verifies the exact original against this view's displayed files.
          const offerInspection = link => {
            const button = document.createElement("button");
            button.type = "button";
            button.textContent = "Closer look…";
            button.onclick = async () => {
              try {
                const parts = new URL(link.href).pathname.split("/");
                if (parts.length !== 10 || parts[5] !== "media") throw Error("Not a take");
                const [round, id, target, reference] = parts.slice(6).map(decodeURIComponent);
                await request("inspect", {round, item: id, target, reference});
              } catch {
                button.textContent = "This take changed. Refresh to try again.";
              }
            };
            link.replaceWith(button);
          };
          new MutationObserver(changes => {
            for (const change of changes) for (const node of change.addedNodes) {
              if (node.nodeType !== Node.ELEMENT_NODE) continue;
              if (node.matches("a.download")) offerInspection(node);
              node.querySelectorAll("a.download").forEach(offerInspection);
              for (const note of node.querySelectorAll(".take-fault p, .hint")) {
                if (note.textContent.startsWith("This browser does not show files of this format.") ||
                    note.textContent.startsWith("Download only.")) {
                  note.textContent = "Use Closer look to open this format.";
                }
              }
            }
          }).observe(find("shell"), {childList: true, subtree: true});
          let restored = false;
          new MutationObserver(() => {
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
