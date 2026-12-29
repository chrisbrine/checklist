import ChecklistTransport
import Foundation

/// IDs are equal only when their bytes are. Two texts that look alike can name two records.
package struct PageID: Hashable, Sendable {
    let id: OpaqueID
    package var text: String { id.rawValue }
    package init(_ text: String) { id = text.opaqueID }
}

package struct PageProject: Equatable, Sendable {
    package let id: String
    package let name: String
    package let archived: Bool
    package let grantGeneration: String?
    package var selector: String { "p1_" + id.utf8.map { String(format: "%02x", $0) }.joined() }
    package init(id: String, name: String, archived: Bool = false, grantGeneration: String? = nil) {
        (self.id, self.name, self.archived, self.grantGeneration) = (id, name, archived, grantGeneration)
    }

    package static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.id.opaqueID == rhs.id.opaqueID && lhs.name.opaqueID == rhs.name.opaqueID &&
            lhs.archived == rhs.archived && lhs.grantGeneration.opaqueID == rhs.grantGeneration.opaqueID
    }
}

/// A part of a reply. Its cursors are already masked.
package struct PageValue: Equatable, Sendable {
    let raw: WatchValue
    init(_ raw: WatchValue) { self.raw = raw }

    package subscript(_ name: String) -> PageValue { .init(raw[name]) }
    package var text: String? { raw.string }
    package var id: PageID? { raw.string.map(PageID.init) }
    package var flag: Bool? { raw.bool }
    package var number: Int64? { raw.integer }
    package var rows: [PageValue] { raw.array.map(PageValue.init) }
    package var names: Set<String> { Set(raw.fields.keys) }

    /// This object as JSON, with only these of its fields.
    func json(only names: Set<String>) -> String? {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        return (try? encoder.encode(raw.fields.filter { names.contains($0.key) })).map { String(decoding: $0, as: UTF8.self) }
    }
}

/// One read as the page writes it, `/v1/…`. The host fills in the parts after it has checked them.
package struct PageAddress: Sendable {
    /// Local to one read, including when a second request repeats the same URL.
    package let readID = UUID()
    package let text: String
    /// The segments after `/v1`, decoded once. The selector of a project stays as it is.
    package let path: [String]
    package let query: [String: String]
    package let project: PageID?

    package init(_ text: String) { (self.text, path, query, project) = (text, [], [:], nil) }

    init(_ text: String, route: NativeProjection.Route) {
        self.text = text
        path = Array(route.path.dropFirst(NativeProjection.ownerWeb.count))
        query = Dictionary(route.arguments.map { ($0.name, $0.value ?? "") }) { first, _ in first }
        project = route.project.map { PageID($0) }
    }
}

/// One exact file: project, record, version and digest.
package struct PageFile: Sendable {
    package struct Attachment: Hashable, Sendable {
        package let ticket: PageID
        package let id: PageID
        /// `original` or `preview`.
        package let representation: String

        package init(ticket: PageID, id: PageID, representation: String) {
            (self.ticket, self.id, self.representation) = (ticket, id, representation)
        }
    }

    let key: AssetKey
    package var project: PageID { .init(key.project.rawValue) }
    package var version: String { String(key.version) }
    package var digest: String { key.digest }

    package var iconID: PageID? {
        guard case .icon(let id) = key.source else { return nil }
        return PageID(id.rawValue)
    }

    init(_ key: AssetKey) { self.key = key }

    package init(_ attachment: Attachment, project: PageProject, version: String, digest: String) throws {
        let ids = [attachment.ticket, attachment.id].map(\.text)
        let path = "/v1/web/projects/\(project.selector)/tickets/\(ids[0])/attachments/\(ids[1])/\(attachment.representation)"
        guard ids.allSatisfy(NativeProjection.identifierValid),
              let address = path.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed),
              let url = URL(string: "checklist-app://localhost\(address)?object_version=\(version)&sha256=\(digest)")
        else { throw PageRefusal() }
        key = try AssetKey(url, project: project)
    }

    /// Nothing for an icon or a take.
    package var attachment: Attachment? {
        guard case .attachment(let ticket, let id, let kind) = key.source else { return nil }
        return .init(ticket: .init(ticket.rawValue), id: .init(id.rawValue), representation: kind)
    }
}

/// Bytes that the app has checked against version, size and digest.
package struct PageFileHandle: Sendable {
    let asset: VerifiedAsset
    package var bytes: Data { asset.bytes }
    package var mediaType: String { asset.mime }
}
