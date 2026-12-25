/// Version 1 consumed by the shared media controls. Only advertise capabilities
/// offered by this read-only view. Strip and decisions stay unavailable.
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
        const portRequest = async (kind, args) => {
          if (args.project_id !== capabilities.project) throw Error("Project changed");
          switch (kind) {
            case "native_page": return request("native");
            case "round_sheet": {
              const sheet = {new_round: "newRound", review_types: "reviewTypes"}[args.sheet];
              if (sheet) return request("sheet", {sheet});
              break;
            }
            case "frames": return frames(args);
          }
          throw Error("Switch to Native for this action.");
        };
        Object.defineProperty(window, "__checklistHost", {value: Object.freeze({
          version: 1, modifier: "⌘", capabilities: Object.freeze(["native_page", "chrome", "frames", "round_sheets"]),
          request: portRequest
        })});
        """
}
