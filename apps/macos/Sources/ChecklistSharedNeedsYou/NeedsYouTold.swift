import ChecklistSharedWeb
import Foundation

/// The draft in the shape that the page reads (`needs-you-host.js`): the text and the state of each field, the files of
/// each question, and which requests have saved text.
package struct NeedsYouDraft {
    package enum Words { case text(String), choice([String], own: String) }
    package typealias File = (name: String, size: Int64?)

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
            files.map { ["name": $0.name, "size": $0.size.map { String($0) } ?? "", "state": state] }
        }
        if seen > 0 || !items.isEmpty { files[field] = ["seen": String(seen), "items": items] as [String: Any] }
    }

    package var json: String { NeedsYouCall.text(["presentation": presentation, "fields": fields, "files": files, "drafts": drafts]) }
}

/// What the app asks the open page: a request, its row in the list, the list from its start without a search, or Your tickets.
package enum NeedsYouCall {
    case open(NeedsYouRequest), row(NeedsYouRequest), list, tickets

    package var json: String {
        func names(_ request: NeedsYouRequest) -> [String: Any] { ["project_id": request.project.text, "request_id": request.id.text] }
        return switch self {
        case .open(let request): Self.text(names(request))
        case .row(let request): Self.text(names(request).merging(["opens": false]) { $1 })
        case .list: Self.text(["segment": "requests", "opens": false] as [String: Any])
        case .tickets: Self.text(["segment": "tickets"])
        }
    }

    /// Equal values give equal texts, so the page hears of a draft only when it changed.
    package static func text(_ value: Any) -> String {
        (try? JSONSerialization.data(withJSONObject: value, options: [.sortedKeys, .fragmentsAllowed, .withoutEscapingSlashes])).map { String(decoding: $0, as: UTF8.self) } ?? "null"
    }
}
