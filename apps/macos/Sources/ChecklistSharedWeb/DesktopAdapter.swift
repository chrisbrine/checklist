import ChecklistPageBrowser
import Foundation

/// The web view of a shared page has a module of its own. These names stay inside this module, so a page module cannot reach it.
typealias MediaBrowser = ChecklistPageBrowser.MediaBrowser
typealias PagePress = ChecklistPageBrowser.PagePress

/// The shared `apps/web/desktop-adapter.js` module installs the portable protocol v1 bridge via `useHost`.
/// Only this thin macOS bootstrap knows about the WKWebView message handler and the Media review page script.
enum DesktopAdapter {
    /// Only an actual ticket can name a row. Retained for `ChecklistSharedTicketsTests` (`TicketEventTests`),
    /// which exercises change formatting in a bare `WKWebView` without bundle URLs.
    static let change = #"""
        function change(frame) {
          const {project, classes, kind, id} = frame;
          const body = {project_id: project, projection: classes[0]};
          if (classes.length > 1) body.projections = classes;
          if ((kind === "task" || kind === "ticket") && classes.includes("tickets") &&
              typeof id === "string" && id && id !== "*" && !/[,\p{Cc}]/u.test(id) &&
              new TextEncoder().encode(id).length <= 512) body.tickets = [{id}];
          return body;
        }
        """#

    private static let bootstrap = """
        (async (view) => {
          const post = message => window.webkit.messageHandlers.desktop.postMessage(message);
          try {
            const {installDesktopAdapter} = await import("checklist-app://localhost/desktop-adapter.js");
            await installDesktopAdapter({
              view,
              modifier: "⌘",
              readOnly: true,
              transport: post,
              configure: __CONFIGURE__,
            });
          } catch {
            try { void post({operation: "failed", version: "1", view, number: "1"}); } catch {}
          }
        })("__VIEW__");
        """

    static func source(view: UUID, script: String?) -> String {
        let configure = script.map { "({capabilities, request}) => {\n\($0)\n}" } ?? "null"
        return bootstrap
            .replacingOccurrences(of: "__CONFIGURE__", with: configure)
            .replacingOccurrences(of: "__VIEW__", with: view.uuidString)
    }
}
