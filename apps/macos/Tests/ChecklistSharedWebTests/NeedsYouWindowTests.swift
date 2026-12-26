import SwiftUI
import WebKit
import XCTest
@testable import ChecklistApp
@testable import ChecklistNeedsYou
@testable import ChecklistNeedsYouPlace
@testable import ChecklistSharedWeb
@testable import ChecklistTransport

/// Two projects with one open request each, for the native page and for the shared one.
final class NeedsYouNetwork: @unchecked Sendable {
    let open = Record<[String]>()

    init(_ projects: [String]) { _ = open.add(projects) }

    private var projects: [String] { open.values.last ?? [] }

    func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        if request.path == "/v1/events" {
            reply.stream()
            reply.write(ActivityFrame.ready("ready"))
            return true
        }
        let parts = request.path.split(separator: "/").map(String.init)
        guard let data = parts.starts(with: ["v1", "owner", "web", "v1"]) ? web(Array(parts.dropFirst(4))) : native(request.path) else { return false }
        OwnerFixture.respond(reply, data: data)
        return true
    }

    private func native(_ path: String) -> [String: Any]? {
        for project in ["p", "q"] where path == "/v1/projects/\(project)/requests/request-1" {
            return ["request": requestRow(withReview: false).merging(["project_id": project]) { $1 }]
        }
        let rows = projects.map { fixtureEntry("request", "request-1").merging(["project_id": $0]) { $1 } }
        return switch path {
        case "/v1/projects": ["projects": ["p", "q"].map { ["id": $0, "name": "Project \($0)", "grant_generation": "1"] }]
        case "/v1/orchestrator": ["designation": NSNull()]
        case "/v1/workspace":
            ["owner_inbox": ["version": 1, "status": "open", "actionable_count": rows.count, "has_more": false, "next_cursor": NSNull(), "rows": rows]]
        case "/v1/tickets": ["schema_version": 1, "tickets_page": [
            "human_task_count": 1, "tasks": [], "triages": [], "ordinary_ids": [], "matched_count": 0, "scoped_count": 1, "next_cursor": NSNull(),
            "previous_cursor": NSNull(), "has_more": false, "statuses": [], "tags": [], "epics": [], "filter_triages": [],
        ]]
        default: nil
        }
    }

    // MARK: - The projections of the shared page

    private func summary(_ project: String) -> [String: Any] {
        ["id": "request-1", "project_id": project, "task_id": "t", "revision": "11", "form_revision": "7", "kind": "request", "target_id": NSNull(),
         "round_id": NSNull(), "title": "Question of \(project)", "status": "open", "blocking": false, "created_at": "2026-12-26T12:00:00Z"]
    }

    private func web(_ path: [String]) -> [String: Any]? {
        if path == ["workspace"] {
            return ["schema_version": 1, "project_id": NSNull(), "parent_id": NSNull(), "rows": projects.map(summary), "has_more": false,
                    "next_cursor": NSNull(), "open_count": String(projects.count), "snoozed_count": "0", "answered_count": "0", "review_count": "0",
                    "review_type_count": "0"]
        }
        if path == ["tickets"] {
            return ["schema_version": 1, "tickets_page": [
                "project_id": NSNull(), "units": [], "counts": ["scoped": "0", "matched": "0", "categories": []],
                "facets": ["statuses": [], "tags": [], "epics": [], "triages": []], "has_more": false, "next_cursor": NSNull(),
            ]]
        }
        guard path.count == 4, path[2...] == ["requests", "request-1"], let project = NativeProjection.projectID(selector: path[1]) else { return nil }
        func field(_ id: String, _ kind: String, _ options: [[String: Any]] = []) -> [String: Any] {
            ["id": id, "label": "Field \(id)", "kind": kind, "required": id != "choice", "multiple": false, "allow_custom": false, "options": options,
             "explains_file": false]
        }
        let fields = [field("notes", "text"), field("choice", "choice", [["id": "one", "label": "First"], ["id": "two", "label": "Second"]])]
        return ["schema_version": 1, "item": [
            "summary": summary(project).merging(["purpose": "question", "task_key": "PX-1", "requester": "Painter", "withheld": []]) { $1 },
            "description": "Read this first.", "fields": fields, "answers": [], "target": NSNull(), "form_identity": String(repeating: "1", count: 64),
            "protected": false, "actions": ["answer", "partial", "snooze", "cancel"], "withheld": [], "files": [], "forms": [], "answer_total": "0",
            "file_totals": ["submitted": "0", "earlier_request": "0", "earlier_review": "0"],
        ]]
    }
}

extension WebPageTests {
    @MainActor
    private func needsYou(_ network: NeedsYouNetwork, pin: String? = nil, _ test: (ReviewWindow, OwnerFixture) async throws -> Void) async throws {
        let bundle = try builtPage(), digest = try Data(contentsOf: bundle.root.appendingPathComponent("asset-manifest.json")).sha256
        let package = WebPackage(root: bundle.root, digest: pin ?? digest), size = CGSize(width: 1100, height: 900)
        try await paired({ network.respond($0, $1, $2) }, package: package, size: size, content: { state, runtime in
            if state.watcher.available, let client = state.watcher.client {
                NeedsYouPlace(watcher: state.watcher, inbox: state.inbox, host: (client, state.needsYou, runtime.connection.desktopEvents),
                              openStorage: { _ in }, links: ({ _ in }, { _ in }))
                    .modifier(WorkspaceInboxReads(watcher: state.watcher, inbox: state.inbox, visit: state.needsYou, open: true))
            }
        }) { window, fixture in
            try await window.wait("both projects") { window.state.watcher.projects.value?.count == 2 }
            try await test(window, fixture)
            XCTAssertEqual(fixture.server.requests.map(\.path).filter { $0.hasPrefix("/v1/commands/") }, [], "Looking at requests sends nothing")
        }
    }

    private var alert: RequestTarget { RequestTarget(project: "q".opaqueID, request: "request-1".opaqueID) }

    /// With both switches on Native the app has no web view. The shared page comes with the switch and goes with it.
    @MainActor
    func testNeedsYouMakesAWebViewOnlyWhileItsOwnSwitchIsOn() async throws {
        try await needsYou(NeedsYouNetwork(["p", "q"])) { window, fixture in
            let visit = window.state.needsYou
            visit.follow(alert)
            try await window.wait("the native request") { !fixture.requests("/v1/projects/q/requests/request-1").isEmpty }
            XCTAssertNil(window.page)
            XCTAssertFalse(fixture.server.requests.contains { $0.path.hasPrefix("/v1/owner/web") }, "Native reads nothing for the shared page")
            visit.preference.shared = true
            try await window.wait("the shared list") { try await window.holds("document.body.innerText.includes('Question of p') && document.body.innerText.includes('Question of q')") }
            XCTAssertEqual(window.page?.accessibilityLabel(), "Needs You")
            XCTAssertFalse(window.state.sharedMedia.shared)
            XCTAssertTrue(window.state.inbox.entries.isEmpty, "The native list is not read behind the shared page")
            XCTAssertEqual(window.state.inbox.count, 2, "The badge still counts")
            let next = RequestTarget(project: "p".opaqueID, request: "request-1".opaqueID)
            visit.open = next // As after a press on another row of the page
            visit.preference.shared = false
            try await window.wait("the end of the web view") { window.page == nil }
            XCTAssertEqual(visit.link?.target?.requestTarget, next, "Native opens the request that the shared page had")
            XCTAssertNil(visit.preference.reason)
        }
    }

    /// The shared page ends for `reason`, and Native opens the request that was asked for.
    @MainActor
    private func assertReturn(_ reason: String, pin: String?, _ end: (ReviewWindow) async throws -> Void) async throws {
        try await needsYou(NeedsYouNetwork(["p", "q"]), pin: pin) { window, fixture in
            let visit = window.state.needsYou
            visit.preference.shared = true
            visit.follow(alert)
            try await end(window)
            try await window.wait("Native") { !visit.preference.shared && window.page == nil }
            XCTAssertTrue(visit.preference.reason?.contains(reason) == true, visit.preference.reason ?? "no reason")
            try await window.wait("the same request") { visit.link?.target?.requestTarget == alert }
            try await window.wait("its record") { !fixture.requests("/v1/projects/q/requests/request-1").isEmpty }
        }
    }

    @MainActor
    func testACrashAndADamagedFileReturnToNativeWithTheSameRequest() async throws {
        try await assertReturn("missing or has changed", pin: "damaged") { _ in }
        try await assertReturn("stopped responding", pin: nil) { window in
            try await window.wait("the page") { try await window.holds("document.body.innerText.includes('Question of p')") }
            let page = try XCTUnwrap(window.page)
            page.navigationDelegate?.webViewWebContentProcessDidTerminate?(page)
        }
    }

    /// The count opens the only open request, and an alert of a project that this window may not read says no name.
    @MainActor
    func testTheCountAndAForeignAlertInTheOpenWindow() async throws {
        let network = NeedsYouNetwork(["q"])
        try await needsYou(network) { window, _ in
            let visit = window.state.needsYou
            visit.arrive()
            try await window.wait("the only request") { visit.open == alert }
            visit.follow(RequestTarget(project: "secret".opaqueID, request: "request-1".opaqueID))
            try await window.wait("the refusal") { visit.notice == "This request is no longer available." }
            XCTAssertEqual(visit.open, alert)
            visit.follow(nil)
            try await window.wait("the older alert") { visit.notice == "Open the request from the list." }
        }
    }

    /// The page of CL-923 on the desk of CL-924. A package without that page skips this.
    @MainActor
    func testTheRealPageWritesIntoTheDeskAndTheStripShowsTheRequest() async throws {
        let main = try String(contentsOf: builtPage().root.appendingPathComponent("main-pane.js"), encoding: .utf8)
        try XCTSkipUnless(main.contains("NeedsYouPage"), "This web package does not open the shared Needs You page yet")
        try await needsYou(NeedsYouNetwork(["p", "q"])) { window, fixture in
            let visit = window.state.needsYou, field = "document.querySelector(\"[data-key='field:notes:text']\")"
            visit.preference.shared = true
            visit.follow(alert)
            try await window.wait("the form") { try await window.holds("\(field) && !\(field).readOnly") }
            let desk = RequestDesk.of(fixture.client, alert)
            XCTAssertNotNil(desk.formRevision, "The strip stands on the read of the app")
            _ = try await window.page?.evaluateJavaScript("""
                \(field).focus();
                for (const key of "Night") document.execCommand("insertText", false, key); // The field refuses a script that only sets its value.
                true
                """)
            try await window.wait("the text in the desk") { desk.projection.fields["notes".opaqueID]?.value.string == "Night" }
            XCTAssertFalse(desk.projection.conflict, "Keys of one page are one text")
            try await desk.flush()
            try await window.wait("the mark for saved text") { try await window.holds("\(field).value === 'Night' && document.querySelector('.ask-safety').dataset.state === 'saved'") }
            let presentation = desk.presentation
            window.state.needsYou.preference.shared = false
            try await window.wait("Native") { window.page == nil }
            XCTAssertEqual(desk.projection.fields["notes".opaqueID]?.value.string, "Night", "Both pages have one draft")
            XCTAssertEqual(presentation, desk.presentation)
        }
    }
}
