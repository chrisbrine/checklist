import Foundation
import XCTest

/// Border Check 3: `ChecklistSharedTickets` holds no client, command, signer, pasteboard, or workspace reference,
/// and `ChecklistTicketPages` hands `ChecklistClient` to the four panel providers alone — never to `TicketsSurface`.
enum TicketNoClientAudit {
    static let forbiddenWords: Set<String> = [
        "ChecklistClient", "OwnerAction", "OwnerCommandJournal", "submit", "sign",
        "WKWebView", "URLSession", "NSPasteboard", "NSWorkspace",
    ]

    static func checkSurfaceFiles(_ files: [(name: String, text: String)]) -> [String] {
        var violations: [String] = []
        for (name, text) in files {
            let words = Set(text.matches(of: /[A-Za-z_][A-Za-z0-9_]*/).map { String($0.output) })
            let bad = words.intersection(forbiddenWords).sorted()
            if !bad.isEmpty {
                violations.append("\(name): forbidden identifiers \(bad.joined(separator: ", "))")
            }
            if name.hasSuffix("Surface.swift") {
                violations.append(contentsOf: checkSurfaceInitializer(name: name, text: text))
            }
        }
        return violations
    }

    private static func checkSurfaceInitializer(name: String, text: String) -> [String] {
        let pattern = /init\s*\(\s*_\s+[a-z]+\s*:\s*([^,)]+)/
        let matches = text.matches(of: pattern)
        guard !matches.isEmpty else { return ["\(name): missing `init(_ reader: any PageReader, ...)`"] }
        return matches.compactMap { match in
            let paramType = String(match.output.1).trimmingCharacters(in: .whitespacesAndNewlines)
            return paramType == "any PageReader" ? nil : "\(name): unexpected surface init first parameter \(paramType)"
        }
    }

    /// Ensures `ChecklistTicketPages` never passes a client into `TicketsSurface(...)`.
    static func checkPagesWiring(_ files: [(name: String, text: String)]) -> [String] {
        var violations: [String] = []
        for (name, text) in files {
            for match in text.matches(of: /TicketsSurface\s*\(([^)]*)\)/) {
                let args = String(match.output.1)
                if args.contains("client") || args.contains("ChecklistClient") {
                    violations.append("\(name): TicketsSurface must never receive client (\(args))")
                }
            }
        }
        return violations
    }
}

final class TicketBorderNoClientTests: XCTestCase {
    func testSharedTicketsContainsZeroClientOrCommandReferences() throws {
        let files = try TicketBorderSources.swiftFiles(in: "Sources/ChecklistSharedTickets")
        XCTAssertEqual(TicketNoClientAudit.checkSurfaceFiles(files), [])
    }

    func testTicketPagesHandsClientOnlyToProvidersNeverToSurface() throws {
        let files = try TicketBorderSources.swiftFiles(in: "Sources/ChecklistTicketPages")
        XCTAssertEqual(TicketNoClientAudit.checkPagesWiring(files), [])
    }

    /// Planted faults for Border Check 3: client, OwnerAction, submit, or handing client to surface must fail.
    func testPlantedFaultsFailNoClientBorderCheck() {
        let withClient = [("TicketsSurface.swift", "init(_ client: ChecklistClient) {}")]
        XCTAssertFalse(TicketNoClientAudit.checkSurfaceFiles(withClient).isEmpty)

        let withOwnerAction = [("Helper.swift", "func make() -> OwnerAction { fatalError() }")]
        XCTAssertFalse(TicketNoClientAudit.checkSurfaceFiles(withOwnerAction).isEmpty)

        let withSubmit = [("Helper.swift", "func submit() {}")]
        XCTAssertFalse(TicketNoClientAudit.checkSurfaceFiles(withSubmit).isEmpty)

        let badWiring = [("TicketPageHost.swift", "let s = TicketsSurface(reader, client: client, sink: router)")]
        XCTAssertFalse(TicketNoClientAudit.checkPagesWiring(badWiring).isEmpty)
    }
}
