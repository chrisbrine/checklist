import ChecklistTransport
import Foundation

public struct EvidenceFile: Sendable {
    public let url: URL
    package let representation: EvidenceRepresentation
    package let version: Int64
    package let sha256: String
    package let released: Bool
    private var onDiscard: (@Sendable () -> Void)?

    init(url: URL, representation: EvidenceRepresentation, version: Int64, sha256: String, released: Bool) {
        (self.url, self.representation, self.version, self.sha256, self.released) =
            (url, representation, version, sha256, released)
    }

    package static func stagedOriginal(url: URL, version: Int64, sha256: String, released: Bool) -> EvidenceFile {
        .init(url: url, representation: .original, version: version, sha256: sha256, released: released)
    }

    package func sharing(_ release: @escaping @Sendable () -> Void) -> EvidenceFile {
        var copy = self
        copy.onDiscard = release
        return copy
    }

    public func discard() {
        if let onDiscard { onDiscard() }
        else { try? FileManager.default.removeItem(at: url.deletingLastPathComponent()) }
    }
}

package struct RetainedAttachment: Hashable, Sendable {
    package let project: OpaqueID
    let attachment: OpaqueID
    let task: OpaqueID?
    package let name: String
    package let version: Int64
    package let bytes: Int64
    package let sha256: String

    package init(_ attachment: OpaqueID, in scope: (project: OpaqueID, task: OpaqueID?), name: String,
                 object: (version: Int64, bytes: Int64, sha256: String)) {
        (self.attachment, project, task, self.name) = (attachment, scope.project, scope.task, name)
        (version, bytes, sha256) = object
    }
}
