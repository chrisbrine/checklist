import ChecklistOwner
import ChecklistProjectSettings
import ChecklistTransport
import Foundation

struct TaxonEditor {
    var kind = ProjectTaxonomyKind.status
    var page = 0
    var selection: ProjectTaxonomyRow?
    var adding = false
    var name = ""
    var order = "0"
    var color = "teal"
    var category = "queued"
    var retirement: StatusRetirement?
    var replacement: ProjectTaxonomyRow?
    var ticketPage = 0
    var targetPage = 0

    private static let colors = ["teal", "blue", "purple", "orange", "green", "pink", "red", "gray"]
    private static let categories = ["queued", "active", "review", "blocked", "parked", "done", "canceled"]

    func groups(in taxonomy: ProjectTaxonomySnapshot) -> [SettingsGroup] {
        if let retirement { return [summary(retirement, in: taxonomy)] }
        if adding || selection != nil { return [form] }
        let rows = taxonomy.rows(kind)
        var controls = [SettingsControl("add_" + kind.rawValue, "Add " + kind.rawValue, "primary")]
        controls += pages("rows", index: page, count: rows.count)
        let title = rows.isEmpty ? "No " + kind.collection : "\(rows.count) " + kind.collection
        return [.init(title, actions: controls)] + rows.enumerated().dropFirst(page * 20).prefix(20).map { index, row in
            let color = row.record.text("color") ?? "Default"
            let order = row.record["sort_order"].integer ?? 0
            let info = [row.category.capitalized, color.capitalized, "Order \(order)"].filter { !$0.isEmpty }
            return .init(row.name, detail: info.joined(separator: " · "), actions: [.init("open_\(index)", "Edit " + row.name)])
        }
    }

    private var form: SettingsGroup {
        let noun = kind.rawValue
        var fields = [SettingsField("name", "Name", name, SettingsField.taxonNameLimit), .select("color", "Color", color, Self.colors),
                      .init("order", "Order", order, 10, kind: "number")]
        if kind == .status && adding { fields.append(.select("category", "Category", category, Self.categories)) }
        var actions = [SettingsControl("save_" + noun, adding ? "Add " + noun : "Save " + noun, "primary"),
                       .init("cancel_edit", "Cancel")]
        if !adding {
            actions.append(kind == .status ? .init("preview_retirement", "Review retirement…") :
                            .init("retire_tag", "Retire tag…", "danger"))
        }
        return .init(selection?.name ?? "New " + noun, draft: "edit_" + noun, fields: fields, actions: actions)
    }

    private func pages(_ name: String, index: Int, count: Int) -> [SettingsControl] {
        var items: [SettingsControl] = []
        if index > 0 { items.append(.init("earlier_" + name, "Previous " + name)) }
        if (index + 1) * 20 < count { items.append(.init("later_" + name, "Next " + name)) }
        return items
    }

    private func targets(in taxonomy: ProjectTaxonomySnapshot) -> [ProjectTaxonomyRow] {
        guard let selection else { return [] }
        return taxonomy.rows(.status).filter { $0.id != selection.id && $0.category == selection.category }
    }

    private func options(in taxonomy: ProjectTaxonomySnapshot) -> [(String, ProjectTaxonomyRow)] {
        targets(in: taxonomy).enumerated().dropFirst(targetPage * 20).prefix(20).map { ("target_\($0.offset)", $0.element) }
    }

    private func summary(_ preview: StatusRetirement, in taxonomy: ProjectTaxonomySnapshot) -> SettingsGroup {
        let count = preview.tickets.count
        let tickets = preview.tickets.dropFirst(ticketPage * 20).prefix(20)
        var lines = ["\(count) affected tickets"] + tickets.map { $0.key + " · " + $0.title }
        var actions = pages("tickets", index: ticketPage, count: count)
        var fields: [SettingsField] = []
        if count > 0 {
            let choices = options(in: taxonomy)
            if choices.isEmpty { lines.append("Add another status in this category first.") }
            else {
                let current = choices.first { $0.1.id == replacement?.id }?.0 ?? ""
                let values = [("", "Choose a status")] + choices.map { ($0.0, $0.1.name) }
                fields = [.init("target", "Replacement status", current, choices: values)]
                actions += pages("replacements", index: targetPage, count: targets(in: taxonomy).count)
            }
        }
        actions.append(.init("cancel_edit", "Cancel"))
        if count == 0 || replacement != nil { actions.append(.init("retire_status", "Retire status…", "danger")) }
        return .init("Retire " + preview.status.name, detail: lines.joined(separator: "\n"),
                     draft: fields.isEmpty ? nil : "edit_remap", fields: fields, actions: actions)
    }

    mutating func edit(_ draft: String, _ values: [String: String], in taxonomy: ProjectTaxonomySnapshot) throws {
        if draft == "edit_remap" {
            replacement = options(in: taxonomy).first { $0.0 == values.field("target") }?.1
            return
        }
        name = values.field("name")
        order = values.field("order")
        color = values.field("color")
        if let value = values["category"] { category = value }
    }

    mutating func navigate(_ control: String, in taxonomy: ProjectTaxonomySnapshot) throws -> Bool {
        switch control {
        case "earlier_rows": page -= 1
        case "later_rows": page += 1
        case "earlier_tickets": ticketPage -= 1
        case "later_tickets": ticketPage += 1
        case "earlier_replacements": targetPage -= 1; replacement = nil
        case "later_replacements": targetPage += 1; replacement = nil
        case "cancel_edit": self = Self(kind: kind, page: page)
        case "add_tag", "add_status": adding = true
        default:
            let rows = taxonomy.rows(kind)
            guard let index = rows.indices.first(where: { "open_\($0)" == control }) else { return false }
            let row = rows[index]
            selection = row
            name = row.name
            category = row.category
            color = row.record.text("color") ?? "teal"
            order = String(row.record["sort_order"].integer ?? 0)
        }
        return true
    }

    func command(_ action: String, basis: ProjectRevision, channel: ProjectSettingsClient) throws -> ProjectCommand {
        var command: ProjectCommand
        switch action {
        case "retire_tag":
            guard let selection, selection.kind == .tag else { throw ClientError.stale }
            command = try selection.command("retire", over: channel)
        case "retire_status":
            command = try retirementCommand(channel)
        default:
            command = try editCommand(basis, channel: channel)
        }
        command.basis = basis
        return command
    }

    private func editCommand(_ basis: ProjectRevision, channel: ProjectSettingsClient) throws -> ProjectCommand {
        let clean = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.isEmpty, name.utf8.count <= SettingsField.taxonNameLimit,
              let index = Int32(order), index >= 0 else { throw ClientError.invalidRequest }
        var fields: [String: WatchValue] = ["name": .string(clean), "color": .string(color), "sort_order": .integer(Int64(index))]
        if adding && kind == .status { fields["category"] = .string(category) }
        return try selection?.command("edit", fields: fields, over: channel) ?? .create(kind, basis: basis, fields: fields)
    }

    private func retirementCommand(_ channel: ProjectSettingsClient) throws -> ProjectCommand {
        guard let retirement, retirement.status.id == selection?.id else { throw ClientError.stale }
        var command = try retirement.command(target: replacement, over: channel)
        if retirement.tickets.isEmpty {
            command.verifyExtra = {
                let latest = try await StatusRetirement.load(retirement.status, over: channel)
                guard latest.tickets.isEmpty else { throw ClientError.stale }
            }
        }
        return command
    }
}
