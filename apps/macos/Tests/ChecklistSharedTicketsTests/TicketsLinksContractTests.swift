import ChecklistSharedTickets
import ChecklistTicketIntents
import Foundation
import XCTest

private struct LinkContractCase: Decodable {
    let name: String
    let text: String
    let links: [String]
}

private struct LinkContractFixture: Decodable {
    let cases: [LinkContractCase]
}

final class TicketsLinksContractTests: XCTestCase {
    private var linksFixtureURL: URL {
        URL(filePath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appending(path: "Shared/links.json")
    }

    func testScannerMatchesAllSharedLinkCases() throws {
        let data = try Data(contentsOf: linksFixtureURL)
        let fixture = try JSONDecoder().decode(LinkContractFixture.self, from: data)
        XCTAssertGreaterThanOrEqual(fixture.cases.count, 10)
        for item in fixture.cases {
            let scanned = TicketsLinkScanner.scan(item.text).map(\.url.absoluteString)
            XCTAssertEqual(scanned, item.links, item.name)
        }
    }

    func testVerifiedLinkRejectsUnsafeAddressesDirectly() throws {
        let unsafe = [
            "http://example.com/insecure",
            "javascript:alert(1)",
            "https://user:pass@example.com/secret",
            "https://@example.com/empty-user",
            "https://example.com/bidi\u{202E}end",
            "https://example.com/" + String(repeating: "a", count: 2_100),
        ]
        for raw in unsafe {
            if let url = URL(string: raw) {
                XCTAssertNil(VerifiedLink(url), raw)
            }
        }
    }
}
