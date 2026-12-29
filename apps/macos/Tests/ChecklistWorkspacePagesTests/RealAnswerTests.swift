import ChecklistSharedNeedsYou
import ChecklistSharedTickets
import ChecklistTestViews
import ChecklistTicketIntents
import ChecklistTransport
import ChecklistWorkspaceSummary
import os
import WebKit
import XCTest
@testable import ChecklistSharedWeb
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspacePages

/// The answers of `Tests/Shared/page-answers.json`. The suites of the server keep them equal to those of today, in names and kinds.
struct RealAnswers {
    private struct Names: Decodable { let pages: [String: Page] }
    private struct Page: Decodable { let reads: [Read] }
    private struct Answers: Decodable { let answers: [String: Answer] }
    private struct Answer: Decodable { let project: String, data: WatchValue }
    struct Read: Decodable {
        let path: String, query: [String], suite: String, example: String
        let surface: [String]?, text: Bool?
    }
    struct Row { let read: Read, address: String, data: WatchValue }

    let rows: [Row]
    let projects: [PageProject]

    init(_ page: String) throws {
        let folder = URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent().appending(path: "Shared")
        func file<T: Decodable>(_ name: String, _ type: T.Type) throws -> T { try JSONDecoder().decode(type, from: Data(contentsOf: folder.appending(path: name))) }
        let answers = try file("page-answers.json", Answers.self).answers
        var found = Set<String>()
        rows = try XCTUnwrap(file("page-names.json", Names.self).pages[page]).reads.filter { $0.text != true }.map { read in
            let answer = try XCTUnwrap(answers[read.suite + " " + read.example], read.example)
            found.formUnion(Self.projects(answer.data).union([answer.project]))
            let address = "/v1/" + read.example.replacingOccurrences(of: "{project}", with: PageProject(id: answer.project, name: "").selector)
            return Row(read: read, address: address, data: answer.data)
        }
        projects = found.sorted().map { PageProject(id: $0, name: "Project \($0)") }
    }

    private static func projects(_ value: WatchValue) -> Set<String> {
        var found = Set(value.fields["project_id"]?.string.map { [$0] } ?? [])
        for child in Array(value.fields.values) + value.array { found.formUnion(projects(child)) }
        return found
    }

    /// The answer to this read of the page. The filter, the size of a page and the search do not matter.
    func row(for query: ProjectionQuery) -> Row? {
        let path = Array(query.path.dropFirst(4)), names = Set(query.arguments.map(\.name))
        return rows.first { row in
            let example = row.address.split(separator: "?")[0].split(separator: "/").dropFirst().map(String.init)
            let surface = query.arguments.first { $0.name == "surface" }?.value
            return example.count == path.count && zip(example, path).allSatisfy { $0 == $1 }
                && names.isSubset(of: row.read.query) && (row.read.surface == nil || row.address.contains("surface=\(surface ?? "")"))
        }
    }
}

/// Nothing behind the page. It takes every wish and does nothing.
@MainActor
final class QuietApp: NeedsYouDesk, OverviewDesk, TicketIntentSink, TicketWindow {
    var presentation: String?
    let draft = #"{"fields":{}}"#
    let isPresentingControl = false
    var query = TicketQuery()
    var opened: [OpenedRecord] = []

    func sheets() async -> Set<String> { [] }
    func select(_ request: NeedsYouRequest, at versions: NeedsYouVersions) async throws { throw PageRefusal() }
    func keep(_ projects: Set<PageID>) {}
    func deselect() {}
    func reread() {}
    func edit(_ field: String, _ change: NeedsYouChange, from source: NeedsYouSource, seen: Int) -> NeedsYouReceipt? { nil }
    func file(_ action: NeedsYouFileAction, field: String, from source: NeedsYouSource, seen: Int) throws {}
    func look(at files: [NeedsYouFile]) throws {}
    func openTicket(_ ticket: PageID, in project: PageID) {}
    func openProject(_ project: PageID) {}
    func openSheet(_ name: String) {}
    func offer(_ title: String, _ action: @escaping @MainActor () -> Void) {}
    func offer(_ title: String, action: @escaping @MainActor () -> Void) {}
    func digestKey(project: PageID?) async throws -> String { "test" }
    func receive(_ intent: TicketIntent) -> Bool { true }
    func remember(_ query: TicketQuery, opened: [OpenedRecord]) {}
    func savedViews(for project: TicketID?) -> [SavedViewSummary] { [] }
}

/// Opens the packaged page in a window of its own.
@MainActor
func show(_ host: DesktopHost, from folder: URL) throws -> (WKWebView, MovieWindow) {
    let web = try XCTUnwrap(host.start(pin: Data(contentsOf: folder.appending(path: "asset-manifest.json")).sha256))
    web.frame = CGRect(x: 0, y: 0, width: 1100, height: 740)
    let window = MovieWindow(contentRect: web.frame, styleMask: .borderless, backing: .buffered, defer: false)
    try window.host(web)
    return (web, window)
}

/// Every shared page on real answers of the server, through the checks of the app, the packaged page and its decoder.
@MainActor
final class RealAnswerTests: XCTestCase {
    private let app = QuietApp()
    private let bridge = WorkspaceDeskBridge(handlers: .init())
    private let suite = "checklist.test.real-answers.\(UUID().uuidString)"
    private let pages = ["media", "needs_you", "tickets", "overview", "agents", "activity", "project_info"]

    override func tearDown() async throws { UserDefaults.standard.removePersistentDomain(forName: suite) }

    private func surface(_ page: String, _ answers: RealAnswers, _ reader: any PageReader) throws -> any PageSurface {
        let own = answers.rows[0].data.fields["project_id"]?.string
        let first = try XCTUnwrap(answers.projects.first { $0.id == own ?? "project-identity" } ?? answers.projects.first)
        switch page {
        case "media": return MediaSurface(project: first)
        case "needs_you": return NeedsYouSurface(projects: answers.projects, desk: app)
        case "tickets": return TicketsSurface(reader, projects: answers.projects, start: .init(projectID: first.id), sink: app, window: app)
        case "overview":
            return OverviewSurface(projects: answers.projects, desk: app, defaults: try XCTUnwrap(UserDefaults(suiteName: suite)))
        default:
            let info = answers.projects.first { answers.rows[0].address.contains($0.selector) } ?? first
            let reader = try XCTUnwrap([WorkspaceReader.agents, .activity, .projectInfo(info)].first { $0.name == page })
            return try XCTUnwrap(reader.registry(projects: answers.projects, desk: bridge, selected: nil).page(page))(ArchiveReader())
        }
    }

    /// What happens to one read: the app cannot use its answer, the service is busy, or it never answers.
    private enum Fault { case unusable, busy, silent }

    /// `asked` hears each read. `bad` is the address of the one that fails.
    private func source(_ answers: RealAnswers, bad: String? = nil, _ fault: Fault = .unusable, asked: @escaping @Sendable (String) -> Void = { _ in }) -> PageSource {
        PageSource(fetch: { query in
            guard let row = answers.row(for: query) else { throw ClientError.refused(status: 404, code: "NOT_FOUND") }
            asked(row.address)
            guard row.address == bad else { return (try JSONEncoder().encode(["data": row.data]), nil) }
            if fault == .silent { try await Task.sleep(for: .seconds(60)) }
            if fault == .busy { throw ClientError.refused(status: 503, code: nil) }
            return (Data(#"{"data":[]}"#.utf8), nil)
        }, load: { _, _ in throw WatchIssue.missing })
    }

    /// `NeedsYouShown` and the others read an answer before the page does, and can refuse it whole.
    func testEveryAnswerPassesTheChecksOfTheApp() async throws {
        for page in pages {
            let answers = try RealAnswers(page)
            let host = DesktopHost(bundle: WebBundle(root: URL(filePath: "/nowhere")), source: source(answers)) { [self] in try! surface(page, answers, $0) }
            defer { host.close() }
            // Overview asks for the time since the last visit, which the app keeps.
            let visit = page == "overview" ? try await host.surface.perform(PageRequest(kind: "begin_digest", fields: [:], view: host.view, number: 1)) : [:]
            for row in answers.rows {
                let address = row.address.replacing(/since=[^&]+/, with: "since=" + (visit["since"] ?? ""))
                do { _ = try await host.scheme.files.reads.read(address, validator: "") }
                catch { XCTFail("\(page) refuses \(row.address.prefix(120)): \(error)") }
            }
        }
    }

    /// The strict decoders refuse a name that is right in another place. The first name is new there, the second one belongs elsewhere.
    func testANameInTheWrongPlaceStaysInTheApp() throws {
        for (page, read, place, stray) in [("overview", "surface=needs_pickup", "rows", "created_at"), ("overview", "surface=overview", "rows", "task_id"),
                                           ("overview", "overview/summary", "overview_requests", "status"), ("project_info", "view=info", "item", "tags")] {
            let answers = try RealAnswers(page), row = try XCTUnwrap(answers.rows.first { $0.address.contains(read) })
            let route = try NativeProjection.route(row.address, in: surface(page, answers, ArchiveReader()).routes)
            func shown(_ data: WatchValue) throws -> WatchValue {
                var projection = DesktopProjection(fields: [], cursorNames: [:]) { _ in }
                let query = ProjectionQuery(route.path, arguments: route.arguments, projectID: route.project)
                return try projection.project(JSONEncoder().encode(["data": data]), query: query, owners: Set(answers.projects.map(\.id.opaqueID)), epoch: 0, fields: route.fields)
            }
            let changed = Self.add(["brand_new", stray], to: place, in: row.data)
            XCTAssertNotEqual(changed, row.data)
            XCTAssertEqual(try shown(changed), try shown(row.data), "\(stray) in \(place) of \(read)")
        }
    }

    private static func add(_ names: [String], to place: String, in value: WatchValue, at parent: String = "") -> WatchValue {
        switch value {
        case .object(let members):
            var copy = members.reduce(into: [String: WatchValue]()) { $0[$1.key] = add(names, to: place, in: $1.value, at: $1.key) }
            for name in names where parent == place && copy[name] == nil && !(place == "rows" && copy["verdict"] != nil) { copy[name] = .string("2026-12-28T00:00:00Z") }
            return .object(copy)
        case .array(let rows): return .array(rows.map { add(names, to: place, in: $0, at: parent) })
        default: return value
        }
    }

    /// Opens a page in a window and gives its words as soon as `isRight` accepts them.
    private func words(of page: String, _ answers: RealAnswers, from source: PageSource, within seconds: Int = 5, _ isRight: (String) -> Bool) async throws -> String {
        let folder = try packagedPage()
        let host = DesktopHost(bundle: WebBundle(root: folder), source: source) { [self] in try! surface(page, answers, $0) }
        host.onFailure = { XCTFail("\(page) closed: \($0.rawValue)") }
        let (web, window) = try show(host, from: folder)
        defer { host.close(); window.close() }
        var text = ""
        for _ in 0..<(seconds * 20) where !host.closed {
            if host.stream.subscribed { text = try await web.evaluateJavaScript("document.body.innerText") as? String ?? "" }
            if host.stream.subscribed, isRight(text) { break }
            try await Task.sleep(for: .milliseconds(50))
        }
        XCTAssertTrue(host.stream.subscribed && web.alphaValue == 1, "\(page) does not open")
        return text
    }

    private static func saysThatAListFailed(_ text: String) -> Bool {
        ["could not load", "couldn’t load", "Couldn’t load", "could not be read", "temporarily unavailable"].contains { text.contains($0) }
    }

    /// The page starts on the answers alone, so its decoder has read each of its first ones. Then each of them fails once: the page still opens and says it.
    func testEveryPageOpensOnRealAnswersAndWithoutAnyOneOfThem() async throws {
        for page in pages {
            let answers = try RealAnswers(page), asked = OSAllocatedUnfairLock(initialState: [String]())
            let whole = try await words(of: page, answers, from: source(answers) { read in asked.withLock { $0.append(read) } }) { !$0.isEmpty }
            XCTAssertFalse(Self.saysThatAListFailed(whole), "\(page) shows \(whole.prefix(600))")
            for address in Set(asked.withLock { $0 }).sorted() { try await checkOpens(page, answers, without: address) }
        }
    }

    private func checkOpens(_ page: String, _ answers: RealAnswers, without address: String) async throws {
        // The icon of a project and the number of its reviews only stay away.
        let isIcon = page != "project_info" && address.split(separator: "?")[0].split(separator: "/").count == 3
        let isQuiet = isIcon || page != "needs_you" && address.contains("owner_inbox_kind=media")
        for fault in [Fault.unusable, .busy] {
            let text = try await words(of: page, answers, from: source(answers, bad: address, fault)) { isQuiet ? !$0.isEmpty : Self.saysThatAListFailed($0) }
            XCTAssertTrue(isQuiet || Self.saysThatAListFailed(text), "\(page) without \(address.prefix(90)) (\(fault)): \(text.prefix(400))")
        }
    }

    /// A list that never answers comes later. The page opens before its own time to open is over, also when it has no other list.
    func testAPageOpensWithoutAListThatNeverAnswers() async throws {
        for (page, list, title) in [("needs_you", "/v1/tickets", "Requests"), ("activity", "/v1/workspace/activity", "Activity")] {
            let answers = try RealAnswers(page), silent = try XCTUnwrap(answers.rows.first { $0.address.hasPrefix(list) })
            let text = try await words(of: page, answers, from: source(answers, bad: silent.address, .silent), within: 12) { $0.contains(title) }
            XCTAssertTrue(text.contains(title), text)
        }
    }
}
