import ChecklistSharedWeb
import Foundation

package enum AdminArea: String, CaseIterable, Sendable {
    case settings, storage, intake, rounds

    var title: String {
        switch self {
        case .settings: "Project Settings"
        case .storage: "Storage and backups"
        case .intake: "Media setup and intake"
        case .rounds: "Media round management"
        }
    }
}

/// One desk owns current access, native drafts and what each displayed control means.
/// Recheck access, selection and revisions after suspension and at the native confirmation.
/// No draft may perform a signed change. Proposals take only a displayed control name.
@MainActor
package protocol AdminDesk: AnyObject {
    var area: AdminArea { get }
    var projectID: String? { get }
    var authorized: Bool { get }
    func read() async throws -> AdminSnapshot
    func draft(_ name: String, values: [String: String]) async throws -> AdminSnapshot
    func propose(_ name: String) async throws -> AdminSnapshot
    func end()
}

package enum AdminStatus: String, Encodable, Sendable {
    case ready, saved, pending, recorded, cancelled, stale, refused
}

/// Encode only the feature's display DTO. Keep raw responses and effect arguments in the desk.
package struct AdminSnapshot: Sendable {
    private struct Payload<Display: Encodable>: Encodable {
        let display: Display
        let drafts: [String: [String: Int]]
        let proposals: [String]
        let status: AdminStatus
        let message: String
    }

    package let json: String
    let drafts: [String: [String: Int]]
    let proposals: Set<String>

    package init(display: some Encodable, drafts: [String: [String: Int]] = [:],
                 proposals: [String] = [], status: AdminStatus = .ready, message: String = "") throws {
        guard Self.valid(drafts, proposals), message.utf8.count <= 1_024
        else { throw PageRefusal() }
        let payload = Payload(display: display, drafts: drafts, proposals: proposals, status: status, message: message)
        let bytes = try JSONEncoder().encode(payload)
        guard bytes.count <= 262_144,
              let body = try JSONSerialization.jsonObject(with: bytes) as? [String: Any],
              let fields = body["display"] as? [String: Any], AdminFields.safe(fields), AdminFields.safe(message)
        else { throw PageRefusal() }
        self.drafts = drafts
        self.proposals = Set(proposals)
        json = String(decoding: bytes, as: UTF8.self)
    }

    private static func valid(_ drafts: [String: [String: Int]], _ proposals: [String]) -> Bool {
        drafts.count <= 128 && proposals.count <= 128 && Set(proposals).count == proposals.count &&
            proposals.allSatisfy(AdminFields.validName) && drafts.keys.allSatisfy(AdminFields.validName) &&
            drafts.values.allSatisfy(AdminFields.validLimits)
    }
}
