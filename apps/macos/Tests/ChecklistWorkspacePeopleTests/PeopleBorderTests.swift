import ChecklistSharedWeb
import ChecklistWorkspacePeople
import Foundation
import XCTest

final class PeopleBorderTests: XCTestCase {
    private let allowedImports: Set<String> = ["ChecklistSharedWeb", "Foundation"]
    private let forbiddenWords: Set<String> = [
        "ChecklistClient", "OwnerAction", "OwnerCommandJournal", "WKWebView",
        "URLSession", "NSPasteboard", "NSWorkspace", "SharedPage", "DesktopEvents",
        "MediaPage", "submit", "sign",
    ]
    private let forbiddenWireFields: Set<String> = [
        "key", "working_directory", "host_path", "workspace_path", "local_path",
        "conversation_id", "issuer_id", "issuer_fingerprint", "public_key",
        "signature", "owner_signature", "proof_id", "claim_token", "attempt_token",
        "session_token", "direction_cursor", "object_key", "url", "command", "credentials",
    ]

    private var moduleRoot: URL {
        URL(filePath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appending(path: "Sources/ChecklistWorkspacePeople")
    }

    private func swiftSources() throws -> [(name: String, text: String)] {
        let urls = try FileManager.default.contentsOfDirectory(at: moduleRoot, includingPropertiesForKeys: nil)
            .filter { $0.pathExtension == "swift" }
            .sorted { $0.lastPathComponent < $1.lastPathComponent }
        XCTAssertFalse(urls.isEmpty)
        return try urls.map { ($0.lastPathComponent, try String(contentsOf: $0, encoding: .utf8)) }
    }

    func testModuleImportsOnlySharedWebAndFoundationWithoutReexports() throws {
        let pattern = #/(?m)^\s*(?:@[A-Za-z_]+(?:\([^)]*\))?\s+)*(?:(?:package|public|internal|private|fileprivate)\s+)?import\s+(?:(?:struct|class|enum|protocol|func|let|var|typealias)\s+)?([A-Za-z_]+)/#
        for (name, text) in try swiftSources() {
            let found = Set(text.matches(of: pattern).map { String($0.output.1) })
            XCTAssertTrue(found.isSubset(of: allowedImports), "\(name): \(found)")
            XCTAssertFalse(text.contains("@testable"), name)
            XCTAssertFalse(text.contains("@_exported"), name)
        }
    }

    func testModuleContainsZeroClientSigningOrHostIdentifiers() throws {
        for (name, text) in try swiftSources() {
            let words = Set(text.matches(of: /[A-Za-z_][A-Za-z0-9_]*/).map { String($0.output) })
            XCTAssertTrue(words.isDisjoint(with: forbiddenWords), "\(name): \(words.intersection(forbiddenWords))")
        }
    }

    /// The name without the kind of row that may have it.
    private func bare(_ field: String) -> String { String(field.split(separator: ".").last ?? "") }

    func testReplyFieldAllowlistsExcludeSecretsAndBareKey() {
        XCTAssertTrue(PeopleReads.agentsFields.filter { $0 != "work.key" }.allSatisfy { !forbiddenWireFields.contains(bare($0)) })
        XCTAssertTrue(PeopleReads.activityFields.allSatisfy { !forbiddenWireFields.contains(bare($0)) })
        XCTAssertTrue(PeopleReads.agentsFields.contains("work.key"))
        XCTAssertTrue(PeopleReads.activityFields.contains("data.reason"))
        XCTAssertFalse(PeopleReads.activityFields.contains("reason"))
    }

    @MainActor
    func testBothSurfacesExposeZeroFiles() throws {
        let project = PeopleHarness.alpha, desk = SpyPeopleDesk()
        let agents = AgentsSurface(projects: [project], desk: desk)
        let activity = ActivitySurface(projects: [project], desk: desk)
        let file = try PageFile(.init(ticket: PageID("t1"), id: PageID("f1"), representation: "original"),
                                project: project, version: "1", digest: String(repeating: "a", count: 64))
        XCTAssertFalse(agents.lists(file))
        XCTAssertFalse(activity.lists(file))
    }
}
