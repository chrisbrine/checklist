import Foundation
import XCTest

/// Border Check 1: import allowlist, no `@testable`/`@_exported` in shared/intent/web modules,
/// and zero WebKit/`ChecklistSharedWeb`/`ChecklistSharedTickets` in native panel modules.
enum TicketImportAudit {
    static func imports(in text: String) -> Set<String> {
        let pattern = #/(?m)^\s*(?:@[A-Za-z_]+(?:\([^)]*\))?\s+)*(?:(?:package|public|internal|private|fileprivate)\s+)?import\s+(?:(?:struct|class|enum|protocol|func|let|var|typealias)\s+)?([A-Za-z_]+)/#
        return Set(text.matches(of: pattern).map { String($0.output.1) })
    }

    static func checkAllowlist(
        files: [(name: String, text: String)],
        allowed: Set<String>,
        forbidAttributes: Bool
    ) -> [String] {
        var violations: [String] = []
        for (name, text) in files {
            let unexpected = imports(in: text).subtracting(allowed).sorted()
            if !unexpected.isEmpty {
                violations.append("\(name): disallowed imports \(unexpected.joined(separator: ", "))")
            }
            if forbidAttributes && text.contains("@testable") {
                violations.append("\(name): forbidden @testable import")
            }
            if forbidAttributes && text.contains("@_exported") {
                violations.append("\(name): forbidden @_exported import")
            }
        }
        return violations
    }

    static func checkForbiddenImports(
        files: [(name: String, text: String)],
        forbidden: Set<String>
    ) -> [String] {
        var violations: [String] = []
        for (name, text) in files {
            let bad = imports(in: text).intersection(forbidden).sorted()
            if !bad.isEmpty {
                violations.append("\(name): forbidden imports \(bad.joined(separator: ", "))")
            }
        }
        return violations
    }
}

final class TicketBorderImportsTests: XCTestCase {
    private let surfaceAllowed: Set<String> = ["Foundation", "SwiftUI", "ChecklistSharedWeb", "ChecklistTicketIntents"]
    private let intentsAllowed: Set<String> = ["Foundation"]
    private let panelForbidden: Set<String> = ["WebKit", "ChecklistSharedWeb", "ChecklistSharedTickets"]
    private let panelFolders = [
        "Sources/ChecklistTicketPanels",
        "Sources/ChecklistNotePanels",
        "Sources/ChecklistEditPanels",
        "Sources/ChecklistGroupPanels",
        "Sources/ChecklistWorkPanels",
    ]

    private func swiftFiles(in folder: String) throws -> [(name: String, text: String)] {
        try TicketBorderSources.swiftFiles(in: folder)
    }

    func testSharedTicketsImportsOnlyAllowedModulesWithoutReexportOrTestable() throws {
        let files = try swiftFiles(in: "Sources/ChecklistSharedTickets")
        let violations = TicketImportAudit.checkAllowlist(files: files, allowed: surfaceAllowed, forbidAttributes: true)
        XCTAssertEqual(violations, [])
    }

    func testTicketIntentsImportsZeroInternalModulesWithoutReexportOrTestable() throws {
        let files = try swiftFiles(in: "Sources/ChecklistTicketIntents")
        let violations = TicketImportAudit.checkAllowlist(files: files, allowed: intentsAllowed, forbidAttributes: true)
        XCTAssertEqual(violations, [])
    }

    func testSharedWebForbidsTestableAndExportedImports() throws {
        let files = try swiftFiles(in: "Sources/ChecklistSharedWeb")
        for (name, text) in files {
            XCTAssertFalse(text.contains("@testable"), "ChecklistSharedWeb/\(name)")
            XCTAssertFalse(text.contains("@_exported"), "ChecklistSharedWeb/\(name)")
        }
    }

    func testPanelModulesNeverImportWebKitOrSharedWebModules() throws {
        for folder in panelFolders {
            let files = try swiftFiles(in: folder)
            let violations = TicketImportAudit.checkForbiddenImports(files: files, forbidden: panelForbidden)
            XCTAssertEqual(violations, [], folder)
        }
    }

    /// Planted faults for Border Check 1: every violation must be caught.
    func testPlantedFaultsFailImportBorderCheck() {
        let ownerInSurface = [("BadSurface.swift", "import ChecklistOwner\nimport Foundation\n")]
        XCTAssertFalse(TicketImportAudit.checkAllowlist(files: ownerInSurface, allowed: surfaceAllowed, forbidAttributes: true).isEmpty)

        let testableInSurface = [("BadSurface.swift", "@testable import ChecklistSharedWeb\n")]
        XCTAssertFalse(TicketImportAudit.checkAllowlist(files: testableInSurface, allowed: surfaceAllowed, forbidAttributes: true).isEmpty)

        let exportedInIntents = [("BadIntents.swift", "@_exported import Foundation\n")]
        XCTAssertFalse(TicketImportAudit.checkAllowlist(files: exportedInIntents, allowed: intentsAllowed, forbidAttributes: true).isEmpty)

        let internalInIntents = [("BadIntents.swift", "import ChecklistTransport\n")]
        XCTAssertFalse(TicketImportAudit.checkAllowlist(files: internalInIntents, allowed: intentsAllowed, forbidAttributes: true).isEmpty)

        let webKitInPanel = [("BadPanel.swift", "import WebKit\nimport SwiftUI\n")]
        XCTAssertFalse(TicketImportAudit.checkForbiddenImports(files: webKitInPanel, forbidden: panelForbidden).isEmpty)

        let sharedTicketsInPanel = [("BadPanel.swift", "import ChecklistSharedTickets\n")]
        XCTAssertFalse(TicketImportAudit.checkForbiddenImports(files: sharedTicketsInPanel, forbidden: panelForbidden).isEmpty)
    }
}
