import ChecklistTestViews
import ChecklistTransport
import WebKit
import XCTest
@testable import ChecklistSharedWeb

/// Use the same projections in the real, pinned WebKit page as in the route
/// tests. A captured synthetic server response can also be replayed unchanged.
actor RoundService {
    let project = DesktopProject(id: "project-identity", name: "Lantern")
    let replies: [String: String]
    let images: URL?
    let picture: Data
    let filename: String
    var changed = false
    var state = "open"
    var visited = Set<String>()

    init(picture: Data = Fixture.pixel, filename: String = "art.png") throws {
        (self.picture, self.filename) = (picture, filename)
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_ROUND_REPLIES"] else {
            replies = [:]
            images = nil
            return
        }
        let capture = URL(fileURLWithPath: path)
        replies = try JSONDecoder().decode([String: String].self, from: Data(contentsOf: capture))
        images = capture.deletingLastPathComponent().appending(path: "images")
    }

    func change() { changed = true; visited.removeAll() }
    func setState(_ value: String) { state = value }

    func read(_ query: ProjectionQuery) throws -> (Data, String?) {
        let parts = Array(query.path.dropFirst(6))
        let path = query.path.last == "workspace" ? "workspace" : parts.joined(separator: "/")
        visited.insert(path)
        var body: String
        if replies.isEmpty {
            body = try fixture(path)
        } else {
            let address = "/" + query.path.dropFirst(3).joined(separator: "/")
            let key = address + (query.arguments.isEmpty ? "" : "?") +
                query.arguments.map { $0.name + "=" + ($0.value ?? "") }.joined(separator: "&")
            guard let reply = replies[key] else { throw WatchIssue.missing }
            body = reply
        }
        if changed { body = body.replacingOccurrences(of: "Pick a look for the hall", with: "Revised round") }
        return (Data(body.utf8), nil)
    }

    private var summary: String {
        """
        {"id":"looks","project_id":"project-identity","revision":"1","type_id":"art","type_title":"Art","type_retired":false,
        "title":"Pick a look for the hall","state":"\(state)","item_count":"2","waiting_count":"1","task":null,"created_at":"2026-12-25T10:00:00Z"}
        """
    }

    private func row(_ id: String, accepted: Bool) -> String {
        """
        {"id":"\(id)","project_id":"project-identity","round_id":"looks","revision":"1","target_id":"\(id)-target",
        "title":"\(id)","order":"\(accepted ? 1 : 0)","disposition":"\(accepted ? "accepted" : "pending")","ready":true,
        "published":true,"metadata":[],"group_path":[],"hint":null,"task":null,"advice_count":0,"advised_candidates":[],
        "review":{"round_title":"Pick a look for the hall","candidates":1,"frame_rate":null,"suggestion":null},
        "originals":[{"reference_id":"ref","version":"1","filename":"\(filename)","sha256":"\(picture.sha256)",
        "size":"\(picture.count)","candidate":1,"reference":null,"take":true}],"missing":[],"texts":[],"decision":null}
        """
    }

    private func fixture(_ path: String) throws -> String {
        let page = #""schema_version":1,"project_id":"project-identity","has_more":false,"next_cursor":null"#
        switch path {
        case "media/types":
            return """
            {"data":{\(page),"parent_id":null,"rows":[{"id":"art","project_id":"project-identity","revision":"1",
            "title":"Art","state":"adopted","enabled":true}]}}
            """
        case "media/rounds": return #"{"data":{\#(page),"parent_id":null,"rows":[\#(summary)]}}"#
        case "media/rounds/looks":
            return """
            {"data":{"schema_version":1,"item":{"summary":\(summary),"layout":{"kind":"image_compare","loops":false,
            "review_in_draft":false,"frame_rate":null,"frame_rate_field_id":null,"primary_slot_id":"image","reference_slot_ids":[]},
            "fields":[],"slots":[{"id":"image","label":"Picture","kind":"image"}],"rubric":"","direction_count":"0",
            "directions":[],"more_directions":null,"context_changed":false,"cancel_reason":null,"predecessor_round_id":null,
            "result":{"sent_at":null,"ticket_count":"0","tickets":[],"more_tickets":null,"unsent":"0","without_ticket":"1"}}}}
            """
        case "media/rounds/looks/items":
            return """
            {"data":{\(page),"parent_id":"looks","rows":[\(row("look-1", accepted: false)),\(row("look-2", accepted: true))],
            "counts":{"total":"2","shown":"2","pending":"1","accepted":"1","changes_requested":"0","needs_look":"0",
            "stale":"0","excluded":"0"},"marks":[]}}
            """
        case "": return #"{"data":{"item":{"icon":null}}}"#
        default:
            guard path == "workspace" else { throw WatchIssue.missing }
            // A server that is newer than the app: the round has a ticket, and the row names it.
            let take = """
            {"id":"look-1","project_id":"project-identity","task_id":"ticket","task_key":"EX-1","revision":"1","form_revision":"1","kind":"media",
            "target_id":"look-1-target","round_id":"looks","title":"look-1","status":"open","blocking":false,"created_at":"2026-12-25T10:00:00Z"}
            """
            return #"{"data":{\#(page),"parent_id":null,"rows":[\#(take)],"review_count":"1","review_type_count":"1","open_count":"1","snoozed_count":"0","answered_count":"0"}}"#
        }
    }
}

extension WebPageTests {
    @MainActor
    func testWholeRoundOnPinnedHostAndLiveContext() async throws {
        let service = try RoundService()
        let bundle = try builtPage()
        let host = DesktopHost(bundle: bundle, project: service.project, fetch: { try await service.read($0) }) { key, size in
            let bytes = try service.images.map { try Data(contentsOf: $0.appending(path: key.digest)) } ?? Fixture.pixel
            return try VerifiedAsset(key: key, version: 1, expectedSize: size ?? 0, bytes: bytes)
        }
        host.onFailure = { XCTFail($0.rawValue) }
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let pin = try String(contentsOf: root.appending(path: "Bundle/WebApp.sha256"), encoding: .utf8)
        let page = try XCTUnwrap(host.start(pin: pin.trimmingCharacters(in: .whitespacesAndNewlines)))
        defer { host.close() }
        page.frame = CGRect(x: 0, y: 0, width: 1100, height: 740)
        let window = MovieWindow(contentRect: page.bounds, styleMask: .borderless, backing: .buffered, defer: false)
        defer { window.orderOut(nil); window.close() }
        try window.host(page)
        let replay = !service.replies.isEmpty
        try await wait("document.querySelectorAll('.card[data-item]').length === \(replay ? 6 : 2)", in: page)
        let title = "document.querySelector('.round-name')?.innerText"
        try await wait(title + "?.includes('Pick a look for the hall') === true", in: page)
        try await wait("document.querySelector('.card img')?.naturalWidth === \(replay ? 800 : 1)", in: page)
        try await wait("document.querySelectorAll(':is(select,button)[aria-label=Options]').length === 1", in: page)
        await service.change()
        _ = try await page.evaluateJavaScript("window.sameDocument = true")
        let event = #"{"event_id":"native","project_id":"project-identity","entity_kind":"media_review_context","entity_id":"c","kind":"media_updated"}"#
        host.stream.receive([try JSONDecoder().decode(ResourceInvalidation.self, from: Data(event.utf8))], reset: false)
        try await wait(title + "?.includes('Revised round') === true && window.sameDocument", in: page)
        let visited = await service.visited
        XCTAssertTrue(["media/types", "media/rounds", "media/rounds/looks", "media/rounds/looks/items"].allSatisfy(visited.contains))
        XCTAssertTrue(host.ready && !host.closed && host.stream.subscribed)
        print("Whole round, \(replay ? 6 : 2) cards, \(replay ? 800 : 1) px original, one Options, context refresh in place, no fallback")
        if !replay { try await verifyMenus(host, page: page, service: service) }
        try await verifyStaleSelection(host, page: page)
        try await verifyActions(host, page: page)
    }

    @MainActor
    private func verifyStaleSelection(_ host: DesktopHost, page: WKWebView) async throws {
        var forms = [MediaSheet]()
        host.sheet = { forms.append($0) }
        let path = "/v1/projects/\(host.project.selector)/media/rounds/looks/items?cursor=" + String(repeating: "0", count: 64)
        let recovered = try await page.callAsyncJavaScript("""
            const reply = await checklistDesktop.request("read", {path, validator:""});
            const ids = {project_id:"project-identity", round_id:"looks", item_id:"no-longer-waiting"};
            for (const sheet of ["close", "link_ticket", "new_round", "review_types"]) {
              await __checklistHost.request("round_sheet", {...ids, sheet});
            }
            return reply.status === 409 && JSON.parse(reply.body).error.code === "CURSOR_RESET";
            """, arguments: ["path": path], contentWorld: .page)
        XCTAssertEqual(recovered as? Bool, true)
        XCTAssertTrue(host.ready && !host.closed)
        XCTAssertEqual(forms, [.round(.close, "looks", nil), .round(.link, "looks", nil), .newRound, .reviewTypes])
    }

    /// Use the exact names exported by the pinned package. Every entry must
    /// reach the host's presentation callback in its corresponding round state.
    @MainActor
    private func verifyMenus(_ host: DesktopHost, page: WKWebView, service: RoundService) async throws {
        var delivered = [String]()
        host.sheet = { delivered.append($0.id) }
        let path = "/v1/projects/\(host.project.selector)/media/rounds/looks"
        var requested = [String]()
        for state in ["draft", "closed", "canceled", "archived", "open"] {
            await service.setState(state)
            let result = try await page.callAsyncJavaScript("""
                const {desktop, roundSheets, generalSheets} = await import("checklist-app://localhost/media-host.js");
                await checklistDesktop.request("read", {path, validator:""});
                const entries = state === "open" ? [...roundSheets[state], ...generalSheets] : roundSheets[state];
                for (const [sheet] of entries) {
                  await desktop().request("round_sheet", {project_id:"project-identity", round_id:"looks", item_id:"look-1", sheet});
                }
                return entries.map(([sheet]) => sheet);
                """, arguments: ["state": state, "path": path], contentWorld: .page)
            requested += try XCTUnwrap(result as? [String])
        }
        XCTAssertEqual(delivered.count, 21)
        XCTAssertEqual(delivered, requested)
    }

    @MainActor
    private func verifyActions(_ host: DesktopHost, page: WKWebView) async throws {
        var sheets = [MediaSheet]()
        host.sheet = { sheets.append($0) }
        _ = try await page.callAsyncJavaScript("""
            const ids = {project_id:"project-identity", round_id:"looks", item_id:"look-1"};
            await __checklistHost.request("round_sheet", {...ids, sheet:"group_decisions"});
            await __checklistHost.request("closer_look", {...ids, target_id:"look-1-target", reference_id:null});
            """, contentWorld: .page)
        XCTAssertEqual(sheets.map(\.id), ["group_decisions", "closer_look"])
        let denied = try await page.callAsyncJavaScript("""
            const valid = {project_id:"project-identity",round_id:"looks",item_id:"look-1",sheet:"close"};
            let count = 0;
            for (const patch of [{method:"sign"}, {sheet:"decide"}, {round_id:"other"}, {project_id:"other"},
              {item_id:"other", sheet:"link_item_ticket"}, {sheet:"publish"}, {item_id:1}]) {
              try { await __checklistHost.request("round_sheet", {...valid,...patch}); } catch { count++; }
            }
            return count;
            """, contentWorld: .page)
        XCTAssertEqual(denied as? Int, 7)
        XCTAssertEqual(sheets.count, 2)
        let retired = try await page.callAsyncJavaScript("""
            const ids = {project_id:"project-identity",round_id:"looks",item_id:"look-1"};
            await __checklistHost.request("selection", {...ids, target_id:"look-1-target",revision:"1"});
            if (__checklistHost.capabilities.includes("native_page")) return false;
            for (const args of [ids, {...ids, round_id:null, item_id:null}]) {
              try { await __checklistHost.request("native_page", args); return false; } catch {}
            }
            return true;
            """, contentWorld: .page)
        XCTAssertEqual(retired as? Bool, true)
        XCTAssertEqual(host.selection, "look-1")
    }
}
