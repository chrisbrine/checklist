/// Version 1 consumed by the shared media controls. Strip means selection reports only.
enum PortablePort {
    static let source = """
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
          if (!Object.hasOwn(forms, kind) || args?.project_id !== capabilities.project) throw Error("Unknown request");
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
          version: 1, modifier: "⌘", capabilities: Object.freeze(["native_page", "chrome", "frames", "round_sheets", "closer_look", "strip", "place"]),
          place: capabilities.place,
          request: portRequest
        })});
        """
}
