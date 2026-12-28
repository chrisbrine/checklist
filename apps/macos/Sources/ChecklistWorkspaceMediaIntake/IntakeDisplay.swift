import ChecklistMedia
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

struct IntakeDisplay: Encodable {
    struct Choice: Encodable {
        let ref: String
        let label: String
        let selected: Bool
    }
    struct Row: Encodable {
        let title: String
        var detail = ""
        var ref: String?
        var selected = false
        var problem: String?
    }
    let section: String
    var scope = UUID().uuidString
    var typeName: String?
    var roundName: String?
    var summary = ""
    var choices: [String: [Choice]] = [:]
    var fields: [String: String] = [:]
    var rows: [Row] = []
}

/// Only a random identifier leaves the visit. Titles can repeat and action
/// references are renewed on reads, so compare the native targets instead.
private struct IntakeSelection: Equatable {
    let keys: [OpaqueID?]
    let files: [IntakeFile]

    init(_ state: IntakeState) {
        let selected: [String?] = [state.filter, state.intakeID, state.row["id"].string, state.slot,
                                   state.item["id"].string, state.ticket["id"].string, state.search]
        keys = (state.editorKeys + selected).map { $0.opaqueID }
        files = state.input == .files ? state.files : []
    }
}

/// The reference map is native-only. A text save keeps existing references
/// valid for a selection made while it was in flight.
struct IntakeControls {
    private let selection: IntakeSelection
    var display: IntakeDisplay
    var drafts: [String: [String: Int]] = [:]
    var actions: [String] = []
    var refs: [String: [String: String]] = [:]

    init(_ state: IntakeState, previous: IntakeControls? = nil, saving: Bool = false) {
        selection = IntakeSelection(state)
        display = .init(section: state.section.rawValue, typeName: state.type.text("title"),
                        roundName: state.round.text("title"), summary: state.notice, fields: state.fields)
        if let previous, previous.selection == selection {
            display.scope = previous.display.scope
            if saving { refs = previous.refs }
        }
        if state.section != .home && state.section != .receipt { actions.append("home") }
        build(state)
    }

    private mutating func build(_ state: IntakeState) {
        switch state.section {
        case .home: home(state)
        case .starter, .type, .adopt: configuration(state)
        case .round, .item:
            if state.section == .round { types(state, enabledOnly: true) }
            drafts["edit_title"] = ["title": 256]
            actions.append(state.section == .round ? "create_round" : "create_item")
        case .source: source(state)
        case .links: links(state)
        case .plan: plan(state)
        case .ready: ready(state)
        case .receipt: actions = state.interruptedUpload ? ["check_receipt"] : ["check_receipt", "retry_original"]
        }
    }

    mutating func reference(_ key: String, id: String) -> String {
        let name = "select_" + key
        drafts[name] = ["ref": 36]
        if let existing = refs[name]?.first(where: { $0.value.opaqueID == id.opaqueID }) { return existing.key }
        let ref = UUID().uuidString
        refs[name, default: [:]][ref] = id
        return ref
    }

    mutating func pick(_ key: String, _ id: String, _ title: String, _ current: String?) {
        let ref = reference(key, id: id)
        let choice = IntakeDisplay.Choice(ref: ref, label: title, selected: current.opaqueID == id.opaqueID)
        display.choices[key, default: []].append(choice)
    }

    private mutating func types(_ state: IntakeState, enabledOnly: Bool = false) {
        for row in state.types where !enabledOnly || row["enabled"].bool == true {
            let stateName = row["state"].string ?? ""
            let suffix = stateName == "adopted" ? "" : " · " + mediaTitle(stateName)
            pick("type", row["id"].string ?? "", (row.text("title") ?? "Type") + suffix, state.type["id"].string)
        }
    }

    private mutating func configuration(_ state: IntakeState) {
        if state.section == .adopt {
            actions.append("adopt")
            display.summary = "Draft · " + (state.type["draft_revision"]["schema"].text("name") ?? "")
            return
        }
        display.roundName = nil
        if state.type == .null {
            for value in MediaStarter.allCases { pick("starter", value.wireID, value.rawValue, state.starter.wireID) }
        }
        if state.section == .starter {
            display.summary = "Leave the name blank to use the starter name."
            drafts["edit_title"] = ["title": 256]
            actions.append("enable_starter")
        } else {
            drafts["edit_type"] = ["title": 256, "definition": 32768, "rubric": 16384]
            actions.append("save_type")
        }
    }

    private mutating func home(_ state: IntakeState) {
        actions += ["refresh", "new_type", "starter"]
        types(state)
        guard state.type != .null else { display.summary = "No review types yet."; return }
        if state.type["state"].string == "retired" {
            actions.append("restore")
        } else {
            actions += ["edit", "retire"]
            if state.type["draft_revision_id"] != state.type["adopted_revision_id"] { actions.append("review") }
            if state.enabled { actions.append("new_round") }
        }
        roundList(state)
    }

    private mutating func roundList(_ state: IntakeState) {
        for filter in ["draft", "open", "closed", "canceled", "archived"] {
            pick("state", filter, mediaTitle(filter), state.filter)
        }
        for round in state.rounds {
            pick("round", round["id"].string ?? "", round.text("title") ?? "Round", state.round["id"].string)
        }
        if state.roundOffset > 0 { actions.append("previous") }
        if state.moreRounds { actions.append("more") }
        if state.round == .null { display.summary = "No \(state.filter) rounds." }
        if state.type["state"].string == "retired", state.round != .null { actions.append("open_retained_round") }
        guard state.enabled, state.live else { return }
        actions.append("links")
        if state.draft {
            actions += ["new_item", "intake", "ready_set"]
            intakes(state)
        }
    }

    private mutating func intakes(_ state: IntakeState) {
        for (index, value) in state.round["intakes"].array.enumerated() {
            let label = mediaTitle(value.text("state") ?? "Saved") + " · \(index + 1)"
            pick("intake", value["id"].string ?? "", label, state.intakeID)
        }
        if state.intakeID != nil { actions.append("resume") }
    }

    private mutating func links(_ state: IntakeState) {
        let selected = state.item["id"].string
        pick("item", "", "Round", selected ?? "")
        for value in state.items {
            pick("item", value["id"].string ?? "", value.text("title") ?? "Item", selected)
        }
        for ticket in state.tickets {
            let title = [ticket.text("key"), ticket.text("title")].compactMap { $0 }.joined(separator: " · ")
            pick("ticket", ticket["id"].string ?? "", title, state.ticket["id"].string)
        }
        drafts["search_tickets"] = ["search": 600]
        actions.append("search")
        if !state.itemPage.previous.isEmpty { actions.append("previous") }
        if state.itemPage.next != nil { actions.append("more") }
        if !state.ticketPage.previous.isEmpty { actions.append("previous_tickets") }
        if state.ticketPage.next != nil { actions.append("more_tickets") }
        if state.ticket != .null { actions.append("link") }
        if state.target["task_id"] != .null || state.target["task"]["id"] != .null { actions.append("unlink") }
        display.summary = state.tickets.isEmpty ? "No matching tickets." : state.target["task"].text("key", "title") ?? ""
    }

    private mutating func source(_ state: IntakeState) {
        for input in MediaIntakeInput.allCases { pick("source", input.rawValue, input.rawValue, state.input.rawValue) }
        if state.input == .files {
            actions.append("choose_files")
            if state.declaredFields.contains("character") { drafts["edit_source"] = ["mapping": 5] }
            display.summary = state.files.isEmpty ? "Choose files in Finder." : "\(state.files.count) files selected"
            display.rows = window(state.files, state.offset).map { .init(title: $0.lastPathComponent) }
        } else {
            drafts["edit_source"] = ["text": 32768]
            if state.input == .tsv {
                let required = ["text"] + state.declaredFields
                let heading = required.count == 1 ? "Required column" : "Required columns"
                display.summary = heading + " · " + required.joined(separator: ", ") + "\nOptional columns · title, slot, group"
            }
        }
        if state.input != .files || !state.files.isEmpty { actions.append("preview") }
        intakes(state)
    }

    private mutating func window<T>(_ values: [T], _ offset: Int) -> ArraySlice<T> {
        if offset > 0 { actions.append("previous") }
        if offset + IntakeState.pageSize < values.count { actions.append("more") }
        return values.dropFirst(offset).prefix(IntakeState.pageSize)
    }

    private mutating func ready(_ state: IntakeState) {
        guard let publication = state.publication else { return }
        display.summary = "\(publication.items.count) ready · Check the complete list before publishing."
        display.rows = window(publication.items, state.offset).map { .init(title: $0.title, detail: "Revision \($0.revision)") }
        actions.append("publish")
    }

    private mutating func planActions(_ plan: IntakePlan, state: IntakeState) {
        let number = plan.record["plan_revision"].display ?? ""
        display.summary = "Plan \(number) · \(plan.rows.count) rows · \(plan.remaining.count) remaining · \(plan.skipped) skipped"
        actions.append("another")
        if state.mappingChanged {
            display.summary += "\nUse Include or Skip to apply this row before continuing."
        } else if plan.finished {
            display.summary += "\nNo rows left to capture."
            if plan.skipped < plan.rows.count { actions.append("ready_set") }
        } else if plan.frozen { actions.append("capture") }
        else if !plan.unresolved { actions.append("confirm") }
    }

    private mutating func plan(_ state: IntakeState) {
        guard let plan = state.plan else { return }
        planActions(plan, state: state)
        if state.row != .null {
            drafts["edit_row"] = ["group": 256]
            for slot in state.slots { pick("slot", slot["id"].string ?? "", slot.text("label", "id") ?? "Slot", state.slot) }
            actions += ["include", "skip"]
        }
        for row in window(plan.rows, state.offset) {
            let captured = row["capture_state"].string == "committed"
            let disposition = captured ? "captured" : row.text("disposition")
            let detail = [disposition.map(mediaTitle), row.text("slot_id", "status")].compactMap { $0 }.joined(separator: " · ")
            let id = row["id"].string ?? ""
            let ref = plan.editable && !captured ? reference("row", id: id) : nil
            display.rows.append(.init(title: row.text("title", "source_name") ?? "Intake row", detail: detail, ref: ref,
                                      selected: row == state.row, problem: problem(row)))
        }
    }

    private func problem(_ row: WatchValue) -> String? {
        if row["capture_error"] != .null { return row["capture_error"].text("message", "code") ?? "Capture failed." }
        guard row["disposition"].string == "unresolved" else { return nil }
        return mediaTitle(row.text("status") ?? "unresolved") + " · Assign a slot and group, or skip this row."
    }
}
