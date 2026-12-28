import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

// workspace-admin-settings-form.js renders this display model. Never serialize a server record.
struct SettingsDisplay: Encodable {
    let title: String
    let section: String
    let sections: [SettingsControl]
    let groups: [SettingsGroup]

    var controls: [SettingsControl] { sections + groups.flatMap(\.actions) }

    func snapshot(_ status: AdminStatus = .ready, _ message: String = "") throws -> AdminSnapshot {
        var offers: [String: [String: Int]] = [:]
        for group in groups {
            guard let draft = group.draft else { continue }
            offers[draft] = Dictionary(uniqueKeysWithValues: group.fields.map { ($0.name, $0.limit) })
        }
        return try AdminSnapshot(display: self, drafts: offers, proposals: controls.map(\.name), status: status, message: message)
    }

    func validate(_ draft: String, values: [String: String]) throws {
        guard let group = groups.first(where: { $0.draft == draft }), values.count == group.fields.count,
              try JSONEncoder().encode(values).count <= 65_536 else { throw ClientError.invalidRequest }
        for field in group.fields {
            guard let value = values[field.name], field.accepts(value) else { throw ClientError.invalidRequest }
        }
    }
}

struct SettingsControl: Encodable {
    let name: String
    let label: String
    let tone: String?

    init(_ name: String, _ label: String, _ tone: String? = nil) {
        self.name = name
        self.label = label
        self.tone = tone
    }
}

struct SettingsGroup: Encodable {
    let title: String
    let detail: String?
    let draft: String?
    let fields: [SettingsField]
    var actions: [SettingsControl]

    init(_ title: String, detail: String? = nil, draft: String? = nil, fields: [SettingsField] = [],
         actions: [SettingsControl] = []) {
        self.title = title
        self.detail = detail
        self.draft = draft
        self.fields = fields
        self.actions = actions
    }
}

struct SettingsField: Encodable {
    static let hintLimit = 400
    static let taxonNameLimit = 100

    struct Choice: Encodable {
        let value: String
        let label: String
    }

    let name: String
    let label: String
    var value: String
    let kind: String
    let choices: [Choice]
    var limit: Int
    private enum CodingKeys: CodingKey { case name, label, value, kind, choices }

    init(_ name: String, _ label: String, _ value: String, _ limit: Int = 200, kind: String = "text") {
        self.name = name
        self.label = label
        self.value = value
        self.kind = kind
        self.limit = limit
        choices = []
    }

    init(_ name: String, _ label: String, _ value: String, choices: [(String, String)]) {
        self.name = name
        self.label = label
        self.value = value
        self.choices = choices.map { Choice(value: $0.0, label: $0.1) }
        limit = 200
        kind = "choice"
    }

    static func select(_ name: String, _ label: String, _ value: String, _ choices: [String]) -> Self {
        .init(name, label, value, choices: choices.map { ($0, $0.replacingOccurrences(of: "_", with: " ").capitalized) })
    }

    static func check(_ name: String, _ label: String, _ value: Bool) -> Self {
        .init(name, label, String(value), 5, kind: "check")
    }

    func accepts(_ text: String) -> Bool {
        guard text.utf8.count <= limit, !text.contains("\0") else { return false }
        switch kind {
        case "check": return Bool(text) != nil
        case "choice": return choices.contains { $0.value == text }
        case "number": return text.allSatisfy { $0.isASCII && $0.isNumber }
        default: return true
        }
    }
}

extension Dictionary where Key == String, Value == String {
    func field(_ key: String) -> String { self[key] ?? "" }
    func checked(_ key: String) -> Bool { self[key] == "true" }
}
