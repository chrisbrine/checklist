import ChecklistOwner
import ChecklistTransport
import Foundation

package struct MediaRoundFence {
    let header: WatchValue
    package init(header: WatchValue) { self.header = header }
    package func revision(idKey: String = "round_id") throws -> [String: WatchValue] {
        [idKey: .string(try header.requiredText("id")),
         "expected_revision": .integer(try header.requiredRevision())]
    }

    package func manifest(idKey: String = "round_id") throws -> [String: WatchValue] {
        var fields = try revision(idKey: idKey)
        fields["observed_context_token"] = .string(try header.requiredText("observed_context_token"))
        fields["manifest_id"] = .string(try header["manifest"].requiredText("id"))
        fields["manifest_digest"] = .string(try header["manifest"].requiredText("digest"))
        return fields
    }
}
