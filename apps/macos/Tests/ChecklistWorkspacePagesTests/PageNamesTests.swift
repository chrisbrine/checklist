@testable import ChecklistSharedNeedsYou
import ChecklistSharedTickets
@testable import ChecklistSharedWeb
@testable import ChecklistWorkspacePages
import Foundation
import XCTest

/// `Tests/Shared/page-names.json` tells the tests of the server what each shared page reads, shows and leaves out. They compare
/// every real answer with it. This test keeps the file equal to the app, so a change on either side is noticed.
@MainActor
final class PageNamesTests: XCTestCase {
    private struct Contract: Decodable { let pages: [String: Page] }
    private struct Page: Decodable {
        let fields: [String]
        let unused: [String: String]
        let reads: [Read]
    }
    private struct Read: Decodable {
        let path: String, query: [String], example: String
        let surface: [String]?, fields: [String]?, text: Bool?
        var line: String { PageNamesTests.line(path, query, surface, fields, text == true) }
    }
    private struct Shown {
        let fields: Set<String>, unused: Set<String>, routes: [PageRoute]
        @MainActor init(_ page: any PageSurface) { (fields, unused, routes) = (page.replyFields, page.unusedFields, page.routes) }
        init(_ fields: Set<String>, _ unused: Set<String>, _ routes: [PageRoute]) { (self.fields, self.unused, self.routes) = (fields, unused, routes) }
    }

    private let project = PageProject(id: "p", name: "Project")

    private func contract() throws -> [String: Page] {
        let tests = URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
        return try JSONDecoder().decode(Contract.self, from: Data(contentsOf: tests.appending(path: "Shared/page-names.json"))).pages
    }

    private func app() throws -> [String: Shown] {
        var pages = ["media": Shown(MediaSurface(project: project)),
                     "needs_you": Shown(NeedsYouReads.fields, NeedsYouReads.unused, NeedsYouReads.routes),
                     "tickets": Shown(TicketsReads.fields, TicketsReads.unused, TicketsReads.routes)]
        let desk = WorkspaceDeskBridge(handlers: .init())
        for reader in [WorkspaceReader.overview, .agents, .activity, .projectInfo(project)] {
            let registry = reader.registry(projects: [project], desk: desk, selected: nil)
            pages[reader.name] = try Shown(XCTUnwrap(registry.page(reader.name))(ArchiveReader()))
        }
        return pages
    }

    private nonisolated static func line(_ path: String, _ query: [String], _ surface: [String]?, _ fields: [String]?, _ isText: Bool) -> String {
        [path, query.sorted().joined(separator: " "), surface?.sorted().joined(separator: " ") ?? "", fields?.sorted().joined(separator: " ") ?? "",
         isText ? "text" : ""].joined(separator: " | ")
    }

    private func line(_ route: PageRoute) -> String {
        let surface: [String]? = if case .words(let words) = route.query["surface"] { Array(words) } else { nil }
        return Self.line(route.path, Array(route.query.keys), surface, route.fields.map(Array.init), route.plainText)
    }

    private func assertSame(_ file: some Sequence<String>, _ app: some Sequence<String>, _ what: String, line: UInt = #line) {
        let (file, app) = (Set(file), Set(app))
        XCTAssertEqual(app.subtracting(file).sorted(), [], "page-names.json lacks \(what)", line: line)
        XCTAssertEqual(file.subtracting(app).sorted(), [], "The app has no longer \(what)", line: line)
    }

    func testTheSharedFileSaysWhatEachPageReadsShowsAndLeavesOut() throws {
        let file = try contract(), app = try app()
        assertSame(file.keys, app.keys, "a page")
        for (name, page) in file {
            let shown = try XCTUnwrap(app[name], name)
            assertSame(page.fields, shown.fields, "a field of \(name)")
            assertSame(page.unused.keys, shown.unused, "an unused field of \(name)")
            assertSame(page.reads.map(\.line), shown.routes.map(line), "a read of \(name)")
            XCTAssertEqual(page.reads.count, shown.routes.count, name)
            XCTAssertTrue(shown.fields.isDisjoint(with: shown.unused), name)
            XCTAssertFalse(page.unused.values.contains(""), "Say why \(name) has no use for a field")
        }
    }

    func testEachExampleIsAnAddressThatThePageMayAsk() throws {
        let app = try app()
        for (name, page) in try contract() {
            for read in page.reads {
                let routes = try XCTUnwrap(app[name]).routes.filter { line($0) == read.line }
                let address = "/v1/" + read.example.replacingOccurrences(of: "{project}", with: project.selector)
                XCTAssertNoThrow(try NativeProjection.route(address, in: routes), "\(name) \(address)")
            }
        }
    }
}
