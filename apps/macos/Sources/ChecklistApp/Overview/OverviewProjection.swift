import ChecklistTransport
import CryptoKit
import Foundation

/// Stable, installation-scoped key shared with the pre-upgrade Overview.
package enum OverviewDigest {
    package static func key(scope: InstallationScope, project: String?) throws -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        let scopeKey = try encoder.encode(scope)
        let identity = scopeKey + Data([0]) + Data((project ?? "").utf8)
        return "checklist.overview.lastVisit." + SHA256.hash(data: identity).map { String(format: "%02x", $0) }.joined()
    }
}
