import ChecklistTransport
import Foundation

enum WatchValue: Codable, Equatable, Sendable {
    case object([String: WatchValue])
    case array([WatchValue])
    case string(String)
    case integer(Int64)
    case number(Double)
    case boolean(Bool)
    case null

    static func == (lhs: Self, rhs: Self) -> Bool {
        switch (lhs, rhs) {
        case (.object(let a), .object(let b)): a == b
        case (.array(let a), .array(let b)): a == b
        case (.string(let a), .string(let b)): a.opaqueID == b.opaqueID
        case (.integer(let a), .integer(let b)): a == b
        case (.number(let a), .number(let b)): a == b
        case (.boolean(let a), .boolean(let b)): a == b
        case (.null, .null): true
        default: false
        }
    }

    init(from decoder: any Decoder) throws {
        let value = try decoder.singleValueContainer()
        if value.decodeNil() { self = .null }
        else if let item = try? value.decode(String.self) { self = .string(item) }
        else if let item = try? value.decode(Bool.self) { self = .boolean(item) }
        else if let item = try? value.decode(Int64.self) { self = .integer(item) }
        else if let item = try? value.decode(Double.self) { self = .number(item) }
        else if let item = try? value.decode([WatchValue].self) { self = .array(item) }
        else { self = .object(try value.decode([String: WatchValue].self)) }
    }

    func encode(to encoder: any Encoder) throws {
        var value = encoder.singleValueContainer()
        switch self {
        case .object(let item): try value.encode(item)
        case .array(let item): try value.encode(item)
        case .string(let item): try value.encode(item)
        case .integer(let item): try value.encode(item)
        case .number(let item): try value.encode(item)
        case .boolean(let item): try value.encode(item)
        case .null: try value.encodeNil()
        }
    }

    subscript(key: String) -> Self { fields[key] ?? .null }
    var fields: [String: Self] { if case .object(let value) = self { value } else { [:] } }
    var array: [Self] { if case .array(let value) = self { value } else { [] } }
    var string: String? { if case .string(let value) = self { value } else { nil } }
    var integer: Int64? { if case .integer(let value) = self { value } else { nil } }
    var bool: Bool? { if case .boolean(let value) = self { value } else { nil } }

    var display: String? {
        switch self {
        case .string(let value): value.isEmpty ? nil : value
        case .integer(let value): String(value)
        case .number(let value): String(value)
        case .boolean(let value): value ? "Yes" : "No"
        default: nil
        }
    }

    func text(_ keys: String...) -> String? { keys.lazy.compactMap { self[$0].display }.first }
}

struct WatchID: Hashable, Sendable {
    let project: String
    let id: String

    init(_ project: String, _ id: String) {
        self.project = project
        self.id = id
    }

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.project.opaqueID == rhs.project.opaqueID && lhs.id.opaqueID == rhs.id.opaqueID
    }

    func hash(into hasher: inout Hasher) {
        hasher.combine(project.opaqueID)
        hasher.combine(id.opaqueID)
    }
}

struct WatchRow: Identifiable, Equatable, Sendable {
    let id: WatchID
    let value: WatchValue

    init?(_ value: WatchValue, project: String? = nil) {
        guard let id = value["id"].string, !id.isEmpty,
              let scope = value["project_id"].string ?? project, !scope.isEmpty,
              project == nil || project.opaqueID == scope.opaqueID else { return nil }
        self.id = WatchID(scope, id)
        self.value = value
    }

    var title: String { value.text("title", "name", "key") ?? id.id }
    var category: String { value["status_category"].string ?? "unknown" }
    var status: String { value.text("status_name", "status", "status_category") ?? "Status unavailable" }
    var epic: WatchID? { value["epic_id"].string.map { WatchID(id.project, $0) } }
    var orchestrator: String {
        let orchestration = value["orchestration"]
        let actor = value["orchestrator"]
        if value["plan"].bool == true { return "Plan" }
        let name = actor.text("actor_display", "label", "session_id") ??
            (orchestration["state"].string == "active" ? orchestration.text("actor_display", "session_id") : nil)
        guard let name else { return "Plan" }
        return value["orchestration_connection"].string == "recovery_required" ? "\(name) · recovery required" : name
    }
}

enum WatchIssue: Error, Equatable {
    case denied, missing, stale, expired, unsupported, changed, failed

    init(_ error: any Error) {
        if let issue = error as? Self { self = issue; return }
        switch error {
        case ClientError.revoked, ClientError.refused(401, _), ClientError.refused(403, _),
             ClientError.refused(404, "SCOPE_DENIED"): self = .denied
        case ClientError.refused(404, _), ClientError.refused(_, "OBJECT_UNAVAILABLE"): self = .missing
        case ClientError.refused(_, "READ_HOLD_EXPIRED"), ClientError.refused(_, "ATTACHMENT_READ_EXPIRED"), ClientError.refused(410, _),
             ClientError.transferInterrupted: self = .expired
        case ClientError.refused(412, _), ClientError.integrity: self = .changed
        case ClientError.responseTooLarge, ClientError.refused(413, _), ClientError.refused(415, _): self = .unsupported
        case ClientError.stale, ClientError.offline, ClientError.reset,
             ClientError.refused(408, _), ClientError.refused(429, _), ClientError.refused(500...599, _),
             ClientError.refused(_, "CURSOR_RESET"): self = .stale
        default: self = .failed
        }
    }

    var title: String {
        switch self {
        case .denied: "Access denied"
        case .missing: "Record or file missing"
        case .stale: "Information may be out of date"
        case .expired: "File access expired"
        case .unsupported: "This file or representation cannot be previewed"
        case .changed: "The selected evidence changed"
        case .failed: "Could not read this information"
        }
    }
}

struct WatchQuery: Equatable, Sendable {
    var project: String?
    var text = ""
    var status = "all"
    var tag = "all"
    var epic: String?
    var triage: String?
    var actualAssignee: String?
    var archived = false
    var locale = Locale.current.identifier(.bcp47)

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.project.opaqueID == rhs.project.opaqueID && lhs.text == rhs.text && lhs.status.opaqueID == rhs.status.opaqueID &&
            lhs.tag.opaqueID == rhs.tag.opaqueID && lhs.epic.opaqueID == rhs.epic.opaqueID &&
            lhs.triage.opaqueID == rhs.triage.opaqueID && lhs.actualAssignee.opaqueID == rhs.actualAssignee.opaqueID &&
            lhs.archived == rhs.archived && lhs.locale == rhs.locale
    }

    func request(cursor: String? = nil, generation: String? = nil) throws -> ProjectionQuery {
        var view = [
            "surface": archived ? "archived" : (project == nil ? "overview" : "tickets"),
            "status_filter": status, "tag_filter": tag, "group_by": "status", "order_by": "manual",
        ]
        view["epic_id"] = epic
        view["triage_id"] = triage
        view["actual_assignee"] = actualAssignee
        let filter = try JSONSerialization.data(withJSONObject: ["view": view], options: [.sortedKeys])
            .base64EncodedString().replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
        var args = [
            URLQueryItem(name: "filter", value: filter),
            URLQueryItem(name: "limit", value: "50"),
            URLQueryItem(name: "locale", value: locale),
        ]
        if !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            args.append(.init(name: "text", value: text))
        }
        if let cursor { args.append(.init(name: "cursor", value: cursor)) }
        return .init(project.map { ["v1", "projects", $0, "tickets"] } ?? ["v1", "tickets"],
                     arguments: args, projectID: project, scopeGeneration: generation)
    }
}

struct WatchTicketPage: Sendable {
    let tasks: [WatchRow]
    let triages: [WatchRow]
    let ordinary: [WatchRow]
    let matched: Int64
    let scoped: Int64
    let next: String?
    let previous: String?
    let facets: [String: [WatchRow]]

    init(_ result: WatchValue, project: String?, excluding denied: Set<OpaqueID>) throws {
        let page = result["tickets_page"]
        guard result["schema_version"].integer == 1, case .array = page["tasks"],
              let matched = page["matched_count"].integer, let scoped = page["scoped_count"].integer,
              matched >= 0, scoped >= matched else { throw ClientError.invalidResponse }
        func rows(_ key: String) -> [WatchRow] {
            page[key].array.compactMap { WatchRow($0, project: project) }.filter { !denied.contains($0.id.project.opaqueID) }
        }
        tasks = rows("tasks")
        triages = rows("triages")
        let ids = Set(page["ordinary_ids"].array.compactMap { $0.string.opaqueID })
        let grouped = Set(triages.flatMap { row in
            row.value["page_member_ids"].array.compactMap(\.string).map { WatchID(row.id.project, $0) }
        })
        ordinary = tasks.filter { ids.contains($0.id.id.opaqueID) && !grouped.contains($0.id) }
        facets = Dictionary(uniqueKeysWithValues: ["statuses", "tags", "epics", "filter_triages"].map { ($0, rows($0)) })
        self.matched = matched
        self.scoped = scoped
        next = page["has_more"].bool == true ? page["next_cursor"].string : nil
        previous = page["previous_cursor"].string
    }

    func members(in triage: WatchRow) -> [WatchRow] {
        let ids = Set(triage.value["page_member_ids"].array.compactMap { $0.string.opaqueID })
        return tasks.filter { $0.id.project.opaqueID == triage.id.project.opaqueID && ids.contains($0.id.id.opaqueID) }
    }
}

extension ChecklistClient {
    func watchRead(_ path: [String], project: String? = nil, generation: String? = nil,
                   _ arguments: [URLQueryItem] = []) async throws -> WatchValue {
        try await read(.init(path, arguments: arguments, projectID: project, scopeGeneration: generation))
            .decode(WatchValue.self)
    }
}
