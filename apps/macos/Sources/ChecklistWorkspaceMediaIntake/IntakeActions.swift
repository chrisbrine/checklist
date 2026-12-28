import ChecklistMedia
import ChecklistOwner
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

extension IntakeVisit {
    func propose(_ name: String) async throws -> AdminSnapshot {
        if requiresRefresh && name == "refresh" {
            try await home()
            return try show()
        }
        guard controls?.actions.contains(name) == true else { throw WatchIssue.changed }
        if name == "check_receipt" && state.interruptedUpload { return try await reconcileUploads() }
        if name == "check_receipt" || name == "retry_original" { return try await recover(retry: name == "retry_original") }
        if try await hasPending() { return try waiting() }
        try await validate()
        if try await navigate(name) { return try show() }
        return try await effect(name)
    }

    private func effect(_ name: String) async throws -> AdminSnapshot {
        switch name {
        case "choose_files": return try await choose()
        case "preview": return try await preview()
        case "capture": return try await capture()
        case "publish": return try await publish()
        case "include", "skip": return try await submit(state.revise(include: name == "include"))
        case "confirm": return try await submit(state.confirm())
        default: return try await submit(state.request(name))
        }
    }

    private func navigate(_ name: String) async throws -> Bool {
        switch name {
        case "home", "refresh": try await home(type: state.type["id"].string, round: state.round["id"].string)
        case "new_type": try await editor(.type, creating: true)
        case "starter": try await editor(.starter, creating: true)
        case "edit": try await editor(.type)
        case "review": try await editor(.adopt)
        case "new_round": try await editor(.round)
        case "new_item": try await editor(.item)
        default: return try await selectDetail(name)
        }
        return true
    }

    private func selectDetail(_ name: String) async throws -> Bool {
        switch name {
        case "open_retained_round": try await openRetainedRound()
        case "links": try await linkPicker()
        case "intake", "another": try await editor(.source)
        case "ready_set": try await ready()
        case "resume":
            guard let id = state.intakeID else { throw WatchIssue.changed }
            try await loadPlan(id)
        default: return try await page(name)
        }
        return true
    }

    private func openRetainedRound() async throws {
        guard state.type["state"].string == "retired", let open = owner?.openRetainedRound else { throw WatchIssue.changed }
        let round = try state.round.requiredText("id")
        try await verify(IntakeCheck(state))
        open(round)
    }

    private func page(_ name: String) async throws -> Bool {
        switch name {
        case "search":
            state.search = state.fields["search"] ?? ""
            state.ticketPage = .init()
            try await loadTickets()
        case "previous_tickets", "more_tickets":
            try state.ticketPage.move(forward: name == "more_tickets")
            try await loadTickets()
        case "previous", "more":
            let forward = name == "more"
            switch state.section {
            case .home:
                state.roundOffset += forward ? 100 : -100
                try await rounds()
            case .links:
                try state.itemPage.move(forward: forward)
                try await loadItems()
            default:
                state.offset += forward ? IntakeState.pageSize : -IntakeState.pageSize
                if state.section == .plan { try await firstRow() }
            }
        default: return false
        }
        return true
    }

    private func choose() async throws -> AdminSnapshot {
        try await verify(IntakeCheck(state))
        guard let files = owner?.dialogs.choose(), !files.isEmpty else { return try show(.cancelled, "Selection cancelled.") }
        try await validate()
        guard files.allSatisfy(\.isFileURL), Set(files).count == files.count else { throw WatchIssue.changed }
        state.files = []
        for url in files {
            let selected = try await IntakeFile.inspect(url)
            try await validate()
            state.files.append(selected)
        }
        state.offset = 0
        uploads = [:]
        return try show(.saved)
    }

    private func preview() async throws -> AdminSnapshot {
        let round = try state.round.requiredText("id")
        let mapping = state.input.mapping(declared: state.declaredFields, filenames: state.fields["mapping"] == "true")
        var fields: [String: WatchValue] = ["round_id": .string(round), "mapping": mapping]
        var detail = state.roundLabel + "\n" + state.input.rawValue + "\n"
        if state.input == .files {
            guard !state.files.isEmpty else { throw WatchIssue.changed }
            detail += state.files.map(\.lastPathComponent).joined(separator: "\n")
            if state.fields["mapping"] == "true" { detail += "\nMap character, action and direction from filenames." }
        } else {
            let text = state.fields["text"] ?? ""
            guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { throw IntakeProblem("Paste the rows to preview.") }
            fields[state.input == .lines ? "text" : "tsv"] = .string(text)
            detail += text
        }
        let check = try IntakeCheck(state)
        let title = state.input == .files ? "Upload and preview" : "Preview intake"
        guard try await approve(title, detail: detail, check: check) else { return try show(.cancelled, "Preview cancelled.") }
        if state.input == .files {
            return try await previewFiles(round, fields: fields, title: title, detail: detail, check: check)
        }
        return try await submit(.init(.preview, round, fields, title, detail), approved: true)
    }

    private func previewFiles(_ round: String, fields: [String: WatchValue], title: String, detail: String,
                              check: IntakeCheck) async throws -> AdminSnapshot {
        let batch = IntakeUploads.begin()
        defer { IntakeUploads.finish(batch) }
        var fields = fields
        var sources: [WatchValue] = []
        for file in state.files {
            let snapshot = try await file.snapshot()
            defer { snapshot.discard() }
            try await validate()
            let upload = MediaIntakeUpload(api: api, roundID: round, file: snapshot.url) { [weak self] in
                guard let self else { throw ClientError.revoked }
                try await self.verify(check)
            }
            upload.recoveryTag = batch
            uploads[file.url] = upload
            sources.append(try await upload.readSource(matching: file.digest))
        }
        fields["sources"] = .array(sources)
        return try await submit(.init(.preview, round, fields, title, detail), approved: true)
    }

    private func capture() async throws -> AdminSnapshot {
        guard let frozen = state.plan, frozen.frozen, !frozen.finished, !state.mappingChanged else { throw WatchIssue.changed }
        let detail = "\(state.roundLabel)\n\(frozen.remaining.count) remaining · \(frozen.skipped) skipped\n"
            + (try frozen.record["plan"].requiredText("digest"))
        guard try await approve("Capture remaining rows", detail: detail, check: IntakeCheck(state))
        else { return try show(.cancelled, "Capture cancelled.") }
        return try await captureChunks(frozen)
    }

    private func captureChunks(_ frozen: IntakePlan) async throws -> AdminSnapshot {
        let approved = IntakeCaptureScope(state)
        for start in stride(from: 0, to: frozen.remaining.count, by: 200) {
            guard approved.matches(state), !state.mappingChanged else {
                return try show(.stale, "Capture stopped. Check the changed round and the remaining rows before continuing.")
            }
            guard let plan = state.plan, plan.id.opaqueID == frozen.id.opaqueID, plan.frozen,
                  plan.record["plan"] == frozen.record["plan"] else { throw WatchIssue.changed }
            let chunk = Array(frozen.remaining.dropFirst(start).prefix(200))
            guard plan.remaining.starts(with: chunk) else { throw WatchIssue.changed }
            let request = try state.modify(.capture, plan: plan, changes: [
                "plan_id": plan.record["confirmed_plan_id"], "row_ids": .array(chunk)
            ], title: "Capture remaining rows")
            let snapshot = try await submit(request, approved: true)
            guard pending == nil, let current = state.plan else { return snapshot }
            try current.checkProgress(from: plan)
            if !current.remaining.elementsEqual(frozen.remaining.dropFirst(start + chunk.count)) {
                return try show(.recorded, "Some rows need attention. Check the remaining rows before continuing.")
            }
        }
        return try show(.recorded, "Capture recorded.")
    }

    private func publish() async throws -> AdminSnapshot {
        guard let plan = state.publication else { throw WatchIssue.changed }
        let names = plan.items.map { "\($0.title) · revision \($0.revision)" }
        let detail = "\(state.roundLabel)\nPublish \(names.count) items?\n" + names.joined(separator: "\n")
        guard try await approve("Publish", detail: detail, check: IntakeCheck(state))
        else { return try show(.cancelled, "Publication cancelled.") }
        let staged = try await plan.staged(using: api.client, project: api.project)
        try await validate()
        var fields: [String: WatchValue] = ["round_id": .string(plan.round), "expected_revision": .integer(plan.revision),
                                            "observed_context_token": .string(plan.contextToken)]
        if let key = staged.stagedSelection { fields["selection"] = .object(["staged": .string(key)]) }
        else { fields["items"] = .array(plan.items.map(\.wire)) }
        return try await submit(.init(.publish, plan.round, fields, "Publish", detail), approved: true)
    }
}
