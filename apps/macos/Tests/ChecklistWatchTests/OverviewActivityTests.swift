@testable import ChecklistOverview
import ChecklistTransport
import XCTest

@MainActor
final class OverviewActivityTests: XCTestCase {
    func testOverviewDigestSeparatesProjectAndInstallation() throws {
        let a = try digestKey(incarnation: "a", project: "p")
        XCTAssertNotEqual(a, try digestKey(incarnation: "b", project: "p"))
        XCTAssertNotEqual(a, try digestKey(incarnation: "a", project: "q"))
        XCTAssertNotEqual(a, try digestKey(incarnation: "a", project: nil))
    }

    func digestKey(incarnation: String, project: String?) throws -> String {
        let scope = try Self.decode([
            "origin": "https://localhost",
            "serverID": "server", "incarnation": incarnation, "authorityEpoch": "1", "issuer": "owner",
            "issuerGeneration": "4",
        ], as: InstallationScope.self)
        return try OverviewDigest.key(scope: scope, project: project)
    }

    nonisolated static func decode<T: Decodable>(_ values: [String: Any], as type: T.Type) throws -> T {
        try JSONDecoder().decode(type, from: JSONSerialization.data(withJSONObject: values))
    }
}
