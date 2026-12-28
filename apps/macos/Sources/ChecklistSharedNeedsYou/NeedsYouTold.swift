import ChecklistSharedWeb
import Foundation

/// The draft in the shape that the page reads (`needs-you-host.js`): the text and the state of each field, the files of
/// each question, and which requests have saved text.
package struct NeedsYouDraft {
    package enum Words { case text(String), choice([String], own: String) }
    package struct File: Equatable, Sendable {
        package let name: String
        package let size: Int64?
        package let isReference: Bool
        package let isDirectory: Bool

        package init(name: String, size: Int64?, isReference: Bool = false, isDirectory: Bool = false) {
            (self.name, self.size, self.isReference, self.isDirectory) = (name, size, isReference, isDirectory)
        }
    }

    private var fields: [String: Any] = [:]
    private var files: [String: Any] = [:]
    private let presentation: String
    private let drafts: [[String: Any]]

    package init(presentation: String, drafts: [NeedsYouRequest]) {
        self.presentation = presentation
        self.drafts = drafts.map { ["project_id": $0.project.text, "request_id": $0.id.text] }
    }

    package mutating func add(_ field: String, _ words: Words, second: String?, receipt: NeedsYouReceipt) {
        let value: Any = switch words {
        case .text(let text): text
        case .choice(let ids, let own): ["selections": ids, "text": own] as [String: Any]
        }
        fields[field] = ["value": value, "version": String(receipt.version), "state": receipt.state,
                         "second": second.map { $0 as Any } ?? NSNull(), "reason": receipt.reason.map { $0 as Any } ?? NSNull()] as [String: Any]
    }

    /// The page names a file by its place in this order.
    package mutating func add(_ field: String, seen: Int, added: [File], beside: [File], unsure: [File]) {
        let items = [("added", added), ("beside", beside), ("unsure", unsure)].flatMap { state, files in
            files.map { file -> [String: Any] in
                var entry: [String: Any] = ["name": file.name, "size": file.size.map { String($0) } ?? "", "state": state]
                if file.isReference {
                    entry["local"] = true
                    entry["kind"] = file.isDirectory ? "directory" : "file"
                }
                return entry
            }
        }
        if seen > 0 || !items.isEmpty { files[field] = ["seen": String(seen), "items": items] as [String: Any] }
    }

    package var json: String { NeedsYouCall.text(["presentation": presentation, "fields": fields, "files": files, "drafts": drafts]) }
}

/// What the app asks the open page: a request, its row in the list, the list from its start without a search, or Your tickets.
package enum NeedsYouCall {
    case open(NeedsYouRequest), row(NeedsYouRequest), list, tickets
    case filtered(project: String?, query: String)

    package var json: String {
        func names(_ request: NeedsYouRequest) -> [String: Any] { ["project_id": request.project.text, "request_id": request.id.text] }
        return switch self {
        case .open(let request): Self.text(names(request))
        case .row(let request): Self.text(names(request).merging(["opens": false]) { $1 })
        case .list: Self.text(["segment": "requests", "opens": false] as [String: Any])
        case .filtered(let project, let query):
            Self.text((["segment": "requests", "opens": false, "project_id": project, "query": query] as [String: Any?]).compactMapValues { $0 })
        case .tickets: Self.text(["segment": "tickets"])
        }
    }

    /// Equal values give equal texts, so the page hears of a draft only when it changed.
    package static func text(_ value: Any) -> String {
        (try? JSONSerialization.data(withJSONObject: value, options: [.sortedKeys, .fragmentsAllowed, .withoutEscapingSlashes])).map { String(decoding: $0, as: UTF8.self) } ?? "null"
    }
}
