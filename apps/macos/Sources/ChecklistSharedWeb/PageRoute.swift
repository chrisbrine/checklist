import Foundation

/// What one name in a query may hold. Only an ID and a text may be escaped.
package enum PageRule: Sendable {
    /// A mask of the host. The cursor of the service never reaches the page.
    case cursor
    case id
    /// The selector of a project in the scope of the page.
    case project
    case number(ClosedRange<Int>)
    case words(Set<String>)
    /// At most so many bytes of text.
    case text(Int)
    /// Unpadded base64url text of at most so many bytes. The surface judges what it says.
    case code(Int)

    func permits(_ value: String, plain: Bool) -> Bool {
        switch self {
        case .id: NativeProjection.identifierValid(value)
        case .text(let limit): value.utf8.count <= limit
        default: plain && permits(plain: value)
        }
    }

    private func permits(plain value: String) -> Bool {
        switch self {
        case .project: NativeProjection.projectID(selector: value) != nil
        case .number(let range): Int(value).map { range.contains($0) && String($0) == value } == true
        case .words(let words): words.contains(value)
        case .cursor: Self.encoded(value, through: 4_096)
        case .code(let limit): Self.encoded(value, through: limit)
        case .id, .text: false
        }
    }

    private static func encoded(_ value: String, through limit: Int) -> Bool {
        value.utf8.count <= limit && value.wholeMatch(of: /[A-Za-z0-9_-]+/) != nil
    }
}

/// One read that a page may ask for. What an address may contain is decided by the host and stays the same.
package struct PageRoute: Sendable {
    private let parts: [String]
    let query: [String: PageRule]
    let required: Set<String>
    let plainText: Bool
    /// The names of this answer, when its rows are of another kind than those of the other answers. Nothing: the names of the page.
    package let fields: Set<String>?
    var path: String { parts.joined(separator: "/") }

    /// - `path`: the segments after `/v1`, such as `projects/{project}/requests/{id}/answers`.
    package init(_ path: String, query: [String: PageRule] = [:], required: Set<String> = [], plainText: Bool = false,
                 fields: Set<String>? = nil) {
        parts = path.split(separator: "/").map(String.init)
        (self.query, self.required, self.plainText, self.fields) = (query, required, plainText, fields)
    }

    /// These names only directly below one of the parents. An empty parent is the answer itself.
    package static func names(_ fields: Set<String>, below parents: Set<String>) -> Set<String> {
        Set(parents.flatMap { parent in fields.map { parent + "." + $0 } })
    }

    func matches(_ path: [String]) -> Bool {
        parts.count == path.count && zip(parts, path).allSatisfy { $0 == "{id}" || $0 == "{project}" || $0 == $1 }
    }

    func permits(_ arguments: [NativeProjection.Argument]) -> Bool {
        required.isSubset(of: arguments.map(\.item.name)) && arguments.allSatisfy { argument in
            query[argument.item.name]?.permits(argument.item.value ?? "", plain: argument.plain) == true
        }
    }
}
