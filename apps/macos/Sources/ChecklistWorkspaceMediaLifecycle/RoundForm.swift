import ChecklistMedia
import ChecklistTransport
import Foundation

package enum MediaLifecyclePlace: String, Sendable {
    case review_context, group_decisions, close, cancel, archive, delete, successor, rework, send_result

    var section: String {
        switch self {
        case .review_context: "context"
        case .group_decisions: "group"
        case .close, .cancel, .archive, .delete: "finish"
        case .successor, .rework: rawValue
        case .send_result: "links"
        }
    }
}

struct RoundForm {
    static let limits = [
        "section": 20, "mode": 12, "items": 16_384, "group": 40, "filter": 24, "decision": 24,
        "note": 8_192, "operation": 36, "successors": 4_096, "carry": 4_096, "title": 512,
        "epic": 40, "rework": 4_096, "direction": 8_192, "reason": 8_192, "context_reason": 8_192, "ticket": 40, "item": 40, "query": 512,
    ]
    static let textFields = ["note", "title", "direction", "reason", "context_reason", "query"]
    var values: [String: String] = [:]
    var pages: [String: Int] = [:]
    var moves: [String] = []
    var seen: [String: MediaRow] = [:]
    var ticketNonce = String(UUID().uuidString.prefix(10))
    let nonce = String(UUID().uuidString.prefix(10))

    subscript(name: String) -> String {
        get { values[name] ?? "" }
        set { values[name] = newValue }
    }

    mutating func accept(_ input: [String: String], records: RoundRecords) throws {
        guard ["items", "all", "group"].contains(input["mode"] ?? "-"),
              ["accepted", "excluded", "changes_requested", "needs_look"].contains(input["decision"] ?? "-"),
              input["filter"] == "" || MediaDisposition(rawValue: input["filter"] ?? "") != nil,
              ["", "context", "group", "successor", "rework", "links", "finish"].contains(input["section"] ?? "-")
        else { throw ClientError.invalidRequest }
        var next = self
        next.values = input.filter { Self.limits[$0.key] != nil }
        try next.checkReferences(records)
        self = next
    }

    private func checkReferences(_ records: RoundRecords) throws {
        _ = try selected("items", max: 1000)
        let successors = try selected("successors")
        let carry = try selected("carry")
        guard carry.allSatisfy({ $0.canCarry && successors.contains($0) }),
              try selected("rework").allSatisfy(\.reworkable) else { throw ClientError.invalidRequest }
        for (name, kind) in [("item", "items"), ("group", "items"), ("ticket", "tickets"), ("epic", "epics")] {
            if !self[name].isEmpty { _ = try reference(name, kind: kind) }
        }
        if !self["ticket"].isEmpty, records.search != self["query"] { throw ClientError.stale }
    }

    func selected(_ field: String, max: Int = 200) throws -> [MediaRow] {
        guard !self[field].isEmpty else { return [] }
        let keys = self[field].components(separatedBy: ",")
        guard keys.count <= max, Set(keys).count == keys.count else { throw ClientError.invalidRequest }
        return try keys.map { try lookup($0, kind: "items") }
    }

    func reference(_ name: String, kind: String) throws -> MediaRow { try lookup(self[name], kind: kind) }

    private func lookup(_ ref: String, kind: String) throws -> MediaRow {
        guard ref.hasPrefix(kind + "-"), let row = seen[ref] else { throw ClientError.invalidRequest }
        return row
    }

    func required(_ name: String) throws -> String {
        let value = self[name].trimmingCharacters(in: .whitespacesAndNewlines)
        guard !value.isEmpty else { throw ClientError.invalidRequest }
        return value
    }

    mutating func move(_ name: String) throws {
        guard moves.contains(name), let kind = name.split(separator: "_").first else { throw ClientError.invalidRequest }
        pages[String(kind), default: 0] += name.hasSuffix("_next") ? 1 : -1
    }

    mutating func slice<T>(_ rows: [T], _ kind: String) -> ArraySlice<T> {
        let size = 24
        let index = min(pages[kind, default: 0], max(0, rows.count - 1) / size)
        pages[kind] = index
        if index > 0 { moves.append(kind + "_previous") }
        if (index + 1) * size < rows.count { moves.append(kind + "_next") }
        return rows.dropFirst(index * size).prefix(size)
    }

    mutating func choices(_ rows: [MediaRow], _ kind: String) -> [RoundChoice] {
        let shown = slice(rows, kind)
        let prefix = kind == "tickets" ? ticketNonce : nonce
        return shown.indices.map { index in
            let row = shown[index], ref = "\(kind)-\(prefix)-\(index)"
            seen[ref] = row
            let title = [row.record.text("key"), row.label].compactMap { $0 }.joined(separator: " · ")
            let detail = [row.groupName, mediaTitle(row.disposition), row.record["task"].text("key") ?? ""]
                .filter { !$0.isEmpty }.joined(separator: " · ")
            return RoundChoice(ref: ref, title: title, detail: detail, canCarry: row.canCarry, canRework: row.reworkable)
        }
    }
}

struct RoundChoice: Encodable {
    let ref: String
    let title: String
    var detail = ""
    var canCarry = false
    var canRework = false
}
