import ChecklistWorkspacePeople
import Foundation
import XCTest
@testable import ChecklistSharedWeb

@MainActor
final class SpyPeopleDesk: PeopleDesk, ActivityDesk {
    var enabledSheets: Set<String> = ["send_note", "grant", "rename", "revoke"]
    var failRevalidation = false
    var beforeRevalidate: @MainActor () -> Void = {}
    var kept: Set<PageID> = []
    var rereads = 0
    var openedProjects: [PageID] = []
    var openedTickets: [(PageID, PageID)] = []
    var openedTriages: [(PageID, PageID)] = []
    var openedWork: [(PageID, PageID)] = []
    var checkedNotes: [PeopleNoteTarget] = []
    var openedComposers: [PeopleNoteTarget] = []
    var openedComputers: [PeopleComputerTarget] = []
    var offers: [(String, @MainActor () -> Void)] = []

    func sheets() async -> Set<String> { enabledSheets }
    func keep(_ projects: Set<PageID>) { kept = projects }
    func reread() { rereads += 1 }
    func openProject(_ project: PageID) { openedProjects.append(project) }
    func openTicket(_ ticket: PageID, in project: PageID) { openedTickets.append((project, ticket)) }
    func openTriage(_ triage: PageID, in project: PageID) { openedTriages.append((project, triage)) }
    func openWork(session: PageID, in project: PageID) { openedWork.append((project, session)) }
    func openComposer(_ target: PeopleNoteTarget) { openedComposers.append(target) }
    func openComputerControl(_ target: PeopleComputerTarget) { openedComputers.append(target) }
    func openSheet(_ sheet: String, project: PageID?, machine: PageID?, session: PageID?) {
        _ = (sheet, project, machine, session)
    }
    func offer(_ title: String, action: @escaping @MainActor () -> Void) { offers.append((title, action)) }

    private func checkFresh() async throws {
        await Task.yield()
        beforeRevalidate()
        if failRevalidation { throw PageRefusal() }
    }

    func revalidateProject(_ project: PageID) async throws { try await checkFresh() }
    func revalidateTicket(_ ticket: PageID, in project: PageID) async throws { try await checkFresh() }
    func revalidateTriage(_ triage: PageID, in project: PageID) async throws { try await checkFresh() }
    func revalidateWork(session: PageID, in project: PageID) async throws { try await checkFresh() }
    func revalidateNote(_ target: PeopleNoteTarget) async throws {
        checkedNotes.append(target)
        try await checkFresh()
    }
    func revalidateComputer(_ target: PeopleComputerTarget) async throws { try await checkFresh() }
}

actor ScriptedPeopleSource {
    private var jsonReply = #"{"data":{}}"#
    private var textReply = ""
    private(set) var fetchCount = 0
    private(set) var textCount = 0

    func setJSON(_ dataBody: String) { jsonReply = #"{"data":\#(dataBody)}"# }
    func setText(_ text: String) { textReply = text }

    func nextJSON() -> (Data, String?) {
        fetchCount += 1
        return (Data(jsonReply.utf8), nil)
    }

    func nextText() -> String {
        textCount += 1
        return textReply
    }
}

@MainActor
final class StubPlaceSurface: PageSurface {
    let title = "Stub"
    let projects: [PageProject]
    let start: [String: String] = [:]
    let capabilities: [String] = []
    let routes = [PageRoute("stub")]
    let replyFields: Set<String> = [
        "project", "isQuiet", "isExact", "session", "id", "anchors", "item", "top",
        "search", "text", "typed", "draft", "message", "body", "cursor", "reason", "extra",
    ]
    let cursorNames: [String: String] = [:]
    let requests: [String: PageRequestRule] = [:]

    init(projects: [PageProject]) { self.projects = projects }
    func delivered(_ reply: PageValue, for address: PageAddress) throws {}
    func lists(_ file: PageFile) -> Bool { false }
    func classes(of change: PageChange) -> [String] { [] }
    func perform(_ request: PageRequest) async throws -> [String: String] { [:] }
    func scope(to projects: [PageProject]) {}
    func end() {}
}

enum PeopleHarness {
    static let alpha = PageProject(id: "proj-alpha", name: "Alpha")
    static let beta = PageProject(id: "proj-beta", name: "Beta")
    static let projects = [alpha, beta]

    @MainActor
    static func reads(
        for surface: any PageSurface,
        projects: [PageProject] = projects,
        source: ScriptedPeopleSource
    ) -> (DesktopReads, PageScope) {
        let scope = PageScope(projects)
        let pageSource = PageSource(
            fetch: { _ in await source.nextJSON() },
            text: { _ in await source.nextText() },
            load: { _, _ in throw PageRefusal() }
        )
        let reads = DesktopReads(
            surface: surface,
            rules: PageRules(surface),
            scope: scope,
            view: "people-view",
            source: pageSource
        )
        return (reads, scope)
    }

    @MainActor
    static func ask(
        _ kind: String,
        _ fields: [String: String],
        on surface: any PageSurface,
        scope: PageScope,
        seq: inout Int
    ) async throws -> [String: String] {
        seq += 1
        let view = UUID()
        let body = fields.merging([
            "view": view.uuidString,
            "version": "1",
            "number": "\(seq)",
            "operation": kind,
        ]) { $1 }
        _ = try DesktopRequest(body, view: view.uuidString, after: seq - 1, rules: surface.requests)
        let request = PageRequest(kind: kind, fields: fields, view: view, number: seq)
        guard scope.allows(request) else { throw PageRefusal() }
        return try await surface.perform(request)
    }

    @MainActor
    static func placeValue(_ json: String, projects: [PageProject] = projects) async throws -> PageValue {
        let stub = StubPlaceSurface(projects: projects)
        let source = ScriptedPeopleSource()
        await source.setJSON(json)
        let (reads, _) = reads(for: stub, projects: projects, source: source)
        return try await reads.value(PageAddress("/v1/stub"))
    }

    @MainActor
    static func rejectReads(_ paths: [String], using reads: DesktopReads, source: ScriptedPeopleSource) async {
        let before = await source.fetchCount
        for path in paths {
            do { _ = try await reads.read(path, validator: ""); XCTFail(path) } catch {}
        }
        let after = await source.fetchCount
        XCTAssertEqual(after, before, "Invalid cursors must fail before transport")
    }

    static func bodyObject(_ reply: Wire) throws -> [String: Any] {
        let body = try XCTUnwrap(reply["body"] as? String)
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(body.utf8)) as? [String: Any])
        return try XCTUnwrap(root["data"] as? [String: Any])
    }

    static func rosterJSON(project: String = "proj-alpha", nextCursor: String? = nil) -> String {
        let hasMore = nextCursor != nil
        let cursor = nextCursor.map { "\"\($0)\"" } ?? "null"
        return """
        {"schema_version":1,"project_id":null,"parent_id":null,"rows":[
          {"project_id":"\(project)","id":"machine-1","label":"Computer 1","session_count":"1","name_source":"verified","platform":"macos","sessions":[
            {"id":"session-1","project_id":"\(project)","machine_id":"machine-1","label":"Session 1","provider":"codex","lifecycle":"active","role":"worker","observation":"observed","activity":"active","last_contact":"2026-12-26T17:20:00Z","environment":"container","stated_role":{"role":"reviewer","note":"Independent","stated_at":"2026-12-26T17:00:00Z"},"work":[
              {"kind":"ticket","project_id":"\(project)","id":"task-7","key":"A-7","title":"Verify reads","state":"review","role":"reviewer","since":"2026-12-26T17:05:00Z"},
              {"kind":"triage","project_id":"\(project)","id":"triage-1","key":"A-T1","title":"Main triage","state":"active","role":"orchestrator","since":"2026-12-26T17:01:00Z"}
            ]}
          ]},
          {"project_id":"\(project)","id":"unknown","label":"Unknown computer","session_count":"1","name_source":"unknown","sessions":[
            {"id":"session-u","project_id":"\(project)","machine_id":null,"label":"Unlinked","provider":"claude","lifecycle":"ended","role":"worker","observation":"unknown"}
          ]}
        ],"has_more":\(hasMore),"next_cursor":\(cursor)}
        """
    }

    static func receivedJSON(project: String = "proj-alpha", session: String = "session-1") -> String {
        """
        {"schema_version":1,"project_id":"\(project)","parent_id":"\(session)","rows":[
          {"id":"del-1","project_id":"\(project)","session_id":"\(session)","task_id":"task-8","message_id":"msg-1","sender":"You","origin":"human_ui","kind":"note","created_at":"2026-12-26T17:10:00Z","text_preview":"Open note","truncated":false,"delivery_state":"queued","acknowledged_at":null,"task_key":"A-8","task_title":"Open ticket","status_category":"active","purpose":"direction","action_requested":"Review","expected_response_state":"pending"},
          {"id":"del-1b","project_id":"\(project)","session_id":"\(session)","task_id":"task-8","message_id":"msg-1","sender":"You","origin":"human_ui","kind":"note","created_at":"2026-12-26T17:10:30Z","text_preview":"Open note","truncated":false,"delivery_state":"relayed","acknowledged_at":null,"task_key":"A-8","task_title":"Open ticket","status_category":"active"},
          {"id":"del-2","project_id":"\(project)","session_id":"\(session)","task_id":"task-9","message_id":"msg-2","sender":"You","origin":"human_ui","kind":"note","created_at":"2026-12-26T17:09:00Z","text_preview":"Closed note","truncated":false,"delivery_state":"acknowledged","acknowledged_at":"2026-12-26T17:11:00Z","task_key":"A-9","task_title":"Done ticket","status_category":"done"},
          {"id":"del-3","project_id":"\(project)","session_id":"\(session)","task_id":"task-10","message_id":"msg-3","sender":"Checklist","origin":"system","kind":"note","created_at":"2026-12-26T17:08:00Z","text_preview":"Unknown status","truncated":false,"delivery_state":"relayed","acknowledged_at":null}
        ],"has_more":false,"next_cursor":null}
        """
    }

    static func activityJSON(
        project: String? = nil,
        rowProject: String = "proj-alpha",
        next: String? = nil,
        previous: String? = nil,
        taskID: String? = "task-7"
    ) -> String {
        let envProject = project.map { "\"\($0)\"" } ?? "null"
        let nextVal = next.map { "\"\($0)\"" } ?? "null"
        let prevVal = previous.map { "\"\($0)\"" } ?? "null"
        let taskVal = taskID.map { "\"\($0)\"" } ?? "null"
        return """
        {"schema_version":1,"workspace_version":1,"surface":"activity","project_id":\(envProject),"rows":[
          {"id":"evt-1","project_id":"\(rowProject)","kind":"ticket_transitioned","created_at":"2026-12-26T17:15:00Z","data":{"reason":"Passed review"},"task_id":\(taskVal)}
        ],"total":"10","has_more":\(next != nil),"next_cursor":\(nextVal),"previous_cursor":\(prevVal)}
        """
    }
}
