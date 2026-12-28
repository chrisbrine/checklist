import ChecklistMedia
import ChecklistOwner
import ChecklistTransport
import Foundation

enum IntakeEffect: String, Codable, Sendable {
    case createType = "media_type_create", reviseType = "media_type_revise", adopt = "media_type_adopt"
    case starter = "media_type_adopt_starter", retire = "media_type_retire", restore = "media_type_restore"
    case round = "media_round_create", item = "media_item_create"
    case linkRound = "media_round_link_task", linkItem = "media_item_link_task"
    case preview = "media_intake_preview", revise = "media_intake_revise", confirm = "media_intake_confirm"
    case capture = "media_intake_capture", publish = "media_round_publish"
}

struct IntakeRequest: Sendable {
    let effect: IntakeEffect
    let subject: String
    let fields: [String: WatchValue]
    let title: String
    let detail: String

    init(_ effect: IntakeEffect, _ subject: String, _ fields: [String: WatchValue], _ title: String, _ detail: String) {
        self.effect = effect
        self.subject = subject
        self.fields = fields
        self.title = title
        self.detail = detail
    }
}

extension IntakeState {
    var roundLabel: String { [type.text("title"), round.text("title")].compactMap { $0 }.joined(separator: " · ") }

    func request(_ name: String) throws -> IntakeRequest {
        switch name {
        case "save_type": return try saveType()
        case "enable_starter":
            var fields: [String: WatchValue] = ["starter": .string(starter.wireID), "expected_revision": .integer(projectRevision)]
            if !title.isEmpty { fields["title"] = .string(title) }
            return IntakeRequest(.starter, starter.wireID, fields, "Enable starter", starter.rawValue + "\n" + title)
        case "adopt", "retire", "restore": return try changeType(name)
        case "create_round", "create_item": return try create(name)
        case "link", "unlink": return try link(name)
        default: throw WatchIssue.changed
        }
    }

    private func create(_ name: String) throws -> IntakeRequest {
        guard !title.isEmpty else { throw IntakeProblem("Enter a name.") }
        let newRound = name == "create_round"
        let id = try (newRound ? type : round).requiredText("id")
        return IntakeRequest(newRound ? .round : .item, id, [
            (newRound ? "type_id" : "round_id"): .string(id), "title": .string(title)
        ], newRound ? "Create draft round" : "Create draft item", roundLabel + "\n" + title)
    }

    private func saveType() throws -> IntakeRequest {
        guard !title.isEmpty else { throw IntakeProblem("Enter a name for the review type.") }
        let definition = Data((fields["definition"] ?? "").utf8)
        guard let data = try? CanonicalJSON.encode(definition),
              case .object(var schema)? = try? JSONDecoder().decode(WatchValue.self, from: data) else {
            throw IntakeProblem("Enter a JSON object for the definition.")
        }
        schema["name"] = .string(title)
        let rubric = fields["rubric"] ?? ""
        var body: [String: WatchValue] = ["title": .string(title), "schema": .object(schema), "rubric": .string(rubric)]
        if type != .null {
            body["type_id"] = .string(try type.requiredText("id"))
            body["expected_revision"] = .integer(try type.requiredRevision())
        }
        let encoded = try JSONEncoder().encode(schema)
        let detail = [title, String(decoding: encoded, as: UTF8.self), rubric].joined(separator: "\n")
        return IntakeRequest(type == .null ? .createType : .reviseType, type["id"].string ?? title, body, "Save draft", detail)
    }

    private func changeType(_ name: String) throws -> IntakeRequest {
        let id = try type.requiredText("id")
        var body: [String: WatchValue] = ["type_id": .string(id), "expected_revision": .integer(try type.requiredRevision())]
        let label = try type.requiredText("title")
        if name == "adopt" {
            body["type_revision_id"] = .string(try type.requiredText("draft_revision_id"))
            body["observed_type_token"] = .string(try type.requiredText("observed_type_token"))
            let detail = [label, fields["definition"] ?? "", fields["rubric"] ?? ""].joined(separator: "\n")
            return IntakeRequest(.adopt, id, body, "Adopt revision", detail)
        }
        let detail = name == "retire" ? label + "\nHistory and originals will be kept. Restore this type to create new rounds." : label
        return IntakeRequest(name == "retire" ? .retire : .restore, id, body, mediaTitle(name) + " review type", detail)
    }

    private func link(_ name: String) throws -> IntakeRequest {
        let selection = item == .null ? MediaLinkTarget.round(round) : .item(item)
        let command = try selection.command(ticket: name == "link" ? ticket.requiredText("id") : nil)
        let label = name == "link" ? [ticket.text("key"), ticket.text("title")].compactMap { $0 }.joined(separator: " · ") : ""
        let detail = [roundLabel, item.text("title"), label].compactMap { $0 }.joined(separator: "\n")
        return IntakeRequest(item == .null ? .linkRound : .linkItem, command.subject, command.fields,
                             name == "link" ? "Link ticket" : "Clear link", detail)
    }

    func modify(_ effect: IntakeEffect, plan: IntakePlan, changes: [String: WatchValue], title: String) throws -> IntakeRequest {
        var fields = changes
        fields["intake_id"] = .string(plan.id)
        fields["expected_revision"] = .integer(try plan.record.requiredRevision())
        let name = "Plan \(plan.record["plan_revision"].display ?? "") · \(plan.rows.count) rows · \(plan.skipped) skipped"
        let detail = [roundLabel, name, plan.record["plan"]["digest"].string].compactMap { $0 }.joined(separator: "\n")
        return IntakeRequest(effect, plan.id, fields, title, detail)
    }

    func revise(include: Bool) throws -> IntakeRequest {
        guard let plan else { throw WatchIssue.changed }
        let changes = try plan.resolution(self, include: include)
        let request = try modify(.revise, plan: plan, changes: ["resolutions": changes], title: include ? "Include row" : "Skip row")
        let detail = [request.detail, row.text("title"), changes.array.first?.text("slot_id"), fields["group"]]
            .compactMap { $0 }.joined(separator: "\n")
        return IntakeRequest(.revise, plan.id, request.fields, request.title, detail)
    }

    func confirm() throws -> IntakeRequest {
        guard let plan, !plan.unresolved, !plan.frozen, plan.editable, !mappingChanged else { throw WatchIssue.changed }
        let header = plan.record["plan"]
        let body: [String: WatchValue] = ["plan_id": .string(try header.requiredText("id")),
                                         "plan_digest": .string(try header.requiredText("digest"))]
        return try modify(.confirm, plan: plan, changes: body, title: "Confirm frozen plan")
    }
}
