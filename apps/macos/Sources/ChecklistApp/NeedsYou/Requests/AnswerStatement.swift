import ChecklistOwner
import Foundation

extension String {
    var stripText: String {
        let plain = unicodeScalars.filter {
            !CharacterSet.controlCharacters.contains($0) || $0 == "\n" || $0 == "\t"
        }
        return String(plain)
    }

    var quotedOption: String { "“" + stripText + "”" }
}

extension WatchValue {
    var visibleCommand: WatchValue {
        var clean = fields
        for key in ["text", "working_directory"] {
            if let value = self[key].string { clean[key] = .string(value.stripText) }
        }
        return .object(clean)
    }
}

extension OwnerRequest {
    var short: RequestQuestion? {
        guard questions.count == 1, fileQuestions.isEmpty, let first = questions.first else { return nil }
        if first.type != "choice" { return first }
        guard !first.multiple, (1...8).contains(first.options.count),
              first.options.allSatisfy({ $0.title.count <= 60 }) else { return nil }
        return first
    }

    var heading: String { (short?.prompt ?? title).stripText }

    var subtitle: String? {
        func words(_ value: String) -> [Substring] { value.split(whereSeparator: \.isWhitespace) }
        return words(heading) == words(title) ? nil : title.stripText
    }

    var requester: String {
        guard let name = entry.requester ?? record.text("requester_display"),
              UUID(uuidString: name) == nil, name != record.text("requester") else { return "Agent" }
        return name.stripText
    }

    var created: Date? {
        guard let raw = record.text("created_at") else { return nil }
        return (try? Date(raw, strategy: .iso8601.time(includingFractionalSeconds: true)))
            ?? (try? Date(raw, strategy: .iso8601))
    }

    var place: String { location(project: nil) }

    func location(project: String?, duplicate: Bool = false) -> String {
        let name = project ?? entry.projectName
        let safe = name == entry.id.project || UUID(uuidString: name) != nil ? "Project" : name
        var pieces = [safe, entry.ticketKey ?? requester]
        if let created {
            if entry.ticketKey == nil { pieces.append(created.formatted(.relative(presentation: .numeric))) }
            if duplicate { pieces.append(created.formatted(date: .abbreviated, time: .standard)) }
        }
        return pieces.joined(separator: " · ").stripText
    }

    func remaining(_ draft: RequestDraft) -> String {
        let guidance = guidance(draft: draft, inspected: [])
        let items = guidance.missingQuestions + guidance.missingFiles
        return items.isEmpty ? " The request stays open." : " Still to answer: " + items.map(\.quotedOption).joined(separator: ", ")
    }

    var commands: [WatchValue] {
        let spec = record["spec"] == .null ? record : record["spec"]
        let commands = [spec["command"]] + spec["questions"].array.map { $0["command"] }
        return commands.filter { $0["text"].string != nil }.map(\.visibleCommand)
    }

    func verification(_ draft: RequestDraft) -> String {
        let details = fence.fields.keys.sorted().compactMap { key -> String? in
            guard key != "direction_cursor" else { return nil }
            let field = fence[key]
            return (field.string ?? field.integer.map(String.init)).map { key + "  " + $0 }
        }
        let targets = evidence.map { $0.name + "  " + ($0.sha256 ?? "") }
        let files = draft.files.values.flatMap { $0.map { file -> String in
            if let ref = file.reference {
                return "\(file.name)  \(ref.attachmentID)  r\(ref.revision)  \(ref.sha256)  stays on this Mac"
            }
            return file.name + "  " + file.sha256
        } }
        return ([place] + details + targets + files).joined(separator: "\n").stripText
    }
}

/// Read exactly the body in the reserved intent. Native records supply only display
/// labels for IDs and immutable file metadata. A failed join disables the action.
struct AnswerStatement {
    let arguments: WatchValue
    let lines: [String]
    let effect: String
    let retrySummary: String

    init(_ plan: AnswerPlan, for form: OwnerRequest) throws {
        let args = try JSONDecoder().decode(WatchValue.self, from: plan.action.intent.arguments)
        arguments = args
        effect = Self.effect(args, plan.response)
        let answers = try args["answers"].array.map { try Self.answer($0, form) }
        let files = try Self.files(args["files"].array, form, plan.draft.files)
        let extra = args["response"].string != "answered" && (!answers.isEmpty || !files.isEmpty)
        let full = form.short == nil && args["response"].string != nil
        let reason = [args["explanation"].string].compactMap { $0?.stripText }.filter { !$0.isEmpty }
        let all = answers + files + reason
        lines = full || extra || args["partial"].bool == true ? all : []
        retrySummary = ([plan.response.title] + all + [args["reason"].string?.stripText, effect].compactMap { $0 })
            .joined(separator: "\n")
    }

    private static func effect(_ args: WatchValue, _ verb: RequestResponse) -> String {
        if verb == .cancel { return "The request is canceled." }
        if let snoozed = args["snoozed"].bool { return snoozed ? "The request is snoozed." : "The request reopens." }
        let complete = args["response"].string == "answered" && args["partial"].bool != true
        let unchecked = args["answers"].array.contains { $0["result"].string == "not_checked" }
        return complete && !unchecked ? "The request closes." : "The request stays open."
    }

    private static func answer(_ row: WatchValue, _ form: OwnerRequest) throws -> String {
        guard let question = form.questions.first(where: { $0.id.opaqueID == row["question_id"].string.opaqueID })
        else { throw WatchIssue.changed }
        func label(_ id: WatchValue) throws -> String {
            guard let choice = question.options.first(where: { $0.id.opaqueID == id.string.opaqueID })
            else { throw WatchIssue.changed }
            return choice.title
        }
        var parts = try row["option_ids"].array.map { try label($0).quotedOption }
        if row["result"] != .null { parts.append(try label(row["result"])) }
        if let text = row["text"].string ?? row["custom_text"].string { parts.append(text.stripText) }
        guard !parts.isEmpty else { throw WatchIssue.changed }
        return question.prompt.stripText + " " + parts.joined(separator: " · ")
    }

    private static func files(_ rows: [WatchValue], _ form: OwnerRequest, _ catalog: [OpaqueID: [AnswerFile]]) throws -> [String] {
        let names = Dictionary(grouping: catalog.values.flatMap { $0 }, by: \.name)
        var lines: [String] = []
        for row in rows {
            let id = try row.requiredText("file_request_id").opaqueID
            guard let question = form.fileQuestions.first(where: { $0.id.opaqueID == id }) else { throw WatchIssue.changed }
            let refs = try selectedFileRefs(row)
            for ref in refs.items {
                lines.append(try fileLine(ref, isReference: refs.isReference, question: question,
                                          catalog: catalog[id] ?? [], duplicateNames: names))
            }
            if let note = row["explanation"].string { lines.append(note.stripText) }
        }
        return lines
    }

    private static func selectedFileRefs(_ row: WatchValue) throws -> (items: [WatchValue], isReference: Bool) {
        let hasObjects = row["object_refs"] != .null
        let hasReferences = row["reference_refs"] != .null
        guard hasObjects != hasReferences else { throw WatchIssue.changed }
        let items = try row.requireArray(hasReferences ? "reference_refs" : "object_refs")
        guard !items.isEmpty else { throw WatchIssue.changed }
        return (items, hasReferences)
    }

    private static func fileLine(
        _ ref: WatchValue, isReference: Bool, question: RequestFileQuestion,
        catalog: [AnswerFile], duplicateNames: [String: [AnswerFile]]
    ) throws -> String {
        guard let file = catalog.first(where: { $0.isReference == isReference && $0.wire == ref }),
              let bytes = file.size else { throw WatchIssue.changed }
        var line = question.prompt.stripText + " " + file.name.stripText + " · " + size(bytes)
        if isReference { line += " · stays on this Mac" }
        if duplicateNames[file.name, default: []].count > 1 {
            let fallback = isReference ? "Earlier reference" : "Earlier upload"
            line += " · " + (file.added?.formatted() ?? fallback) + " · " + file.sha256.prefix(8)
        }
        return line
    }

    private static func size(_ bytes: Int64) -> String {
        if bytes < 1024 { return "\(bytes) bytes" }
        return String(format: "%.3g KB", Double(bytes) / 1024)
    }
}
