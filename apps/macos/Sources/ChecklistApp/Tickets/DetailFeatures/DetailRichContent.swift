import ChecklistOwner
import ChecklistTransport
import Foundation

struct DetailRichContent {
    let blocks: [Block]
    let source: String?
    let verified: Bool

    struct Block {
        let id: String
        let type: String
        let fallback: String
        let value: WatchValue

        init?(_ value: WatchValue) {
            guard let id = value["block_id"].string, !id.isEmpty, id.utf8.count <= 64,
                  let type = value["type"].string, let fallback = value["fallback"].string else { return nil }
            self.id = id
            self.type = type
            self.fallback = fallback
            self.value = value
        }

        var reference: DetailMediaReference? { .init(value["attachment_ref"]) }
    }

    init(_ value: WatchValue, text: String, digest: String?, raw: String? = nil) {
        let rawBlocks = value["blocks"].array
        let blocks = rawBlocks.compactMap(Block.init)
        let ids = Set(blocks.map { $0.id.opaqueID })
        let fallback = blocks.map(\.fallback).joined(separator: "\n\n")
        let canonical = raw.map { Data($0.utf8) } ?? (try? CanonicalJSON.encode(JSONEncoder().encode(value)))
        source = canonical.flatMap { String(data: $0, encoding: .utf8) }
        verified = Self.matches(digest: digest, content: canonical, text: text)
        if value["schema_version"].integer == 1,
           (1...32).contains(rawBlocks.count), ids.count == rawBlocks.count, fallback.utf8.elementsEqual(text.utf8) {
            self.blocks = blocks
        } else { self.blocks = [] }
    }

    private static func matches(digest: String?, content: Data?, text: String) -> Bool {
        guard let digest, let content, let canonical = String(data: content, encoding: .utf8),
              let raw = try? JSONEncoder().encode(text), let canonicalText = try? CanonicalJSON.encode(raw),
              let quoted = String(data: canonicalText, encoding: .utf8) else { return false }
        let pair = "{\"content\":" + canonical + ",\"text\":" + quoted + "}"
        return Data(pair.utf8).ownerDigest == digest
    }
}

public struct DetailMediaReference: Hashable, Sendable {
    public let attachment: String
    public let sha256: String
    public let representation: EvidenceRepresentation

    init?(_ value: WatchValue) {
        guard let attachment = value["attachment_id"].string, !attachment.isEmpty,
              let sha256 = value["sha256"].string, sha256.utf8.count == 64,
              sha256.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }),
              let name = value["representation"].string,
              let representation = EvidenceRepresentation(rawValue: name) else { return nil }
        self.attachment = attachment
        self.sha256 = sha256
        self.representation = representation
    }

    public func target(on ticket: WatchID) -> EvidenceTarget? {
        EvidenceTarget(.object([
            "attachment_id": .string(attachment), "sha256": .string(sha256),
        ]), ticket: ticket, reference: true)
    }
}

extension WatchValue {
    var finiteNumber: Double? {
        switch self {
        case .integer(let value): Double(value)
        case .number(let value) where value.isFinite: value
        default: nil
        }
    }
}
