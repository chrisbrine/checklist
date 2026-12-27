@testable import ChecklistSharedWeb
import ChecklistWorkspaceSummary
import Foundation
import XCTest


@MainActor
final class SpySummaryDesk: OverviewDesk, ProjectInfoDesk {
    var kept: Set<PageID> = []
    var rereads = 0
    var openedProjects: [PageID] = []
    var openedTickets: [(PageID, PageID)] = []
    var openedInbox: [(PageID?, String?, PageID?, String?)] = []
    var openedSettings: [PageID] = []
    var offered: [(String, @MainActor () -> Void)] = []
    var allowProject = true
    var allowTicket = true
    var allowRequest = true
    var allowSettings = true
    var beforeValidate: @MainActor () async -> Void = {}

    func keep(_ projects: Set<PageID>) { kept = projects }
    func reread() { rereads += 1 }
    func openProject(_ project: PageID) { openedProjects.append(project) }
    func openTicket(_ ticket: PageID, in project: PageID) { openedTickets.append((project, ticket)) }
    func openInbox(project: PageID?, kind: String?, id: PageID?, query: String?) { openedInbox.append((project, kind, id, query)) }
    func openSettings(project: PageID) { openedSettings.append(project) }
    func offer(_ title: String, action: @escaping @MainActor () -> Void) { offered.append((title, action)) }

    func validateProject(_ project: PageID) async -> Bool { _ = project; await beforeValidate(); return allowProject }
    func validateTicket(_ ticket: PageID, in project: PageID) async -> Bool { _ = (ticket, project); await beforeValidate(); return allowTicket }
    func validateRequest(project: PageID, kind: String, id: PageID) async -> Bool { _ = (project, kind, id); await beforeValidate(); return allowRequest }
    func validateSettings(project: PageID) async -> Bool { _ = project; await beforeValidate(); return allowSettings }

    var identity = "installation.owner"
    func digestKey(project: PageID?) async throws -> String {
        await beforeValidate()
        guard allowProject else { throw PageRefusal() }
        return identity + "." + (project?.text ?? "all")
    }
}

private actor ScriptedBodySource {
    private var queue: [Data] = []
    func enqueue(_ body: String) { queue.append(Data(body.utf8)) }
    func next() throws -> (Data, String?) {
        guard !queue.isEmpty else { throw PageRefusal() }
        return (queue.removeFirst(), nil)
    }
}

@MainActor
private final class PlaceStubSurface: PageSurface {
    let title = "Place"
    let projects: [PageProject]
    let start: [String: String] = [:]
    let capabilities: [String] = []
    let routes = [PageRoute("place")]
    let replyFields: Set<String>
    let cursorNames: [String: String] = [:]
    let requests: [String: PageRequestRule] = [:]

    init(projects: [PageProject], fields: Set<String>) { (self.projects, self.replyFields) = (projects, fields) }
    func delivered(_ reply: PageValue, for address: PageAddress) throws {}
    func lists(_ file: PageFile) -> Bool { false }
    func classes(of change: PageChange) -> [String] { [] }
    func perform(_ request: PageRequest) async throws -> [String: String] { [:] }
    func scope(to projects: [PageProject]) {}
    func end() {}
}

@MainActor
final class SummaryReadHarness {
    let view = UUID()
    private let fetcher = ScriptedBodySource()
    private let reads: DesktopReads
    let surface: any PageSurface
    private var seq = 0

    init(surface: any PageSurface) {
        self.surface = surface
        let source = PageSource(fetch: { [fetcher] _ in try await fetcher.next() }, load: { _, _ in throw PageRefusal() })
        self.reads = DesktopReads(surface: surface, rules: PageRules(surface), scope: PageScope(surface.projects), view: view.uuidString, source: source)
    }

    @discardableResult
    func deliver(_ dataJSON: String, path: String) async throws -> [String: Any] {
        await fetcher.enqueue(#"{"data":\#(dataJSON)}"#)
        let reply = try await reads.read(path, validator: "")
        let body = try XCTUnwrap(reply["body"] as? String)
        let decoded = try JSONSerialization.jsonObject(with: Data(body.utf8)) as? [String: Any]
        return try XCTUnwrap(decoded?["data"] as? [String: Any])
    }

    @discardableResult
    func ask(_ kind: String, _ fields: [String: String] = [:]) async throws -> [String: String] {
        seq += 1
        let body = fields.merging(["view": view.uuidString, "version": "1", "number": "\(seq)", "operation": kind]) { $1 }
        let parsed = try DesktopRequest(body, view: view.uuidString, after: seq - 1, rules: surface.requests)
        let request = PageRequest(kind: parsed.kind, fields: parsed.fields, view: view, number: parsed.number)
        guard PageScope(surface.projects).allows(request) else { throw PageRefusal() }
        return try await surface.perform(request)
    }

    func refuse(_ kind: String, _ fields: [String: String] = [:], line: UInt = #line) async {
        do {
            try await ask(kind, fields)
            XCTFail("Allowed " + kind, line: line)
        } catch {}
    }

    func makeRequest(_ kind: String, _ fields: [String: String] = [:]) -> PageRequest {
        seq += 1
        return PageRequest(kind: kind, fields: fields, view: view, number: seq)
    }

    static func placeValue(_ json: String, fields: Set<String>, projects: [PageProject]) async throws -> PageValue {
        let stub = PlaceStubSurface(projects: projects, fields: fields), fetcher = ScriptedBodySource()
        await fetcher.enqueue(#"{"data":\#(json)}"#)
        let source = PageSource(fetch: { _ in try await fetcher.next() }, load: { _, _ in throw PageRefusal() })
        let reads = DesktopReads(surface: stub, rules: PageRules(stub), scope: PageScope(projects), view: UUID().uuidString, source: source)
        return try await reads.value(PageAddress("/v1/place"))
    }

    static func iconFile(project: PageProject, object: String, version: String, digest: String) throws -> PageFile {
        let raw = "checklist-app://localhost/v1/web/projects/\(project.selector)/icon/\(object)?object_version=\(version)&sha256=\(digest)"
        return PageFile(try AssetKey(try XCTUnwrap(URL(string: raw)), project: project))
    }
}
