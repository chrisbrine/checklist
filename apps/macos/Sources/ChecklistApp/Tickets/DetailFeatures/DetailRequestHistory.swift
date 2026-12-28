import ChecklistOwner
import ChecklistTransport
import Foundation

struct DetailRequestHistoryRow: Identifiable {
    let reference: DetailRequestReference
    let summary: WatchValue
    let savedResponse: OpaqueID?
    var id: OpaqueID { reference.id }

    init?(_ summary: WatchValue, ticket: WatchID) {
        guard let reference = DetailRequestReference(summary: summary, ticket: ticket) else { return nil }
        self.reference = reference
        self.summary = summary
        savedResponse = summary["latest_response_id"].string.flatMap { $0.isEmpty ? nil : $0.opaqueID }
    }
}
