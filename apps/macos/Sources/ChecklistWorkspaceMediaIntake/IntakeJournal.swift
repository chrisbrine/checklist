import ChecklistMedia
import ChecklistOwner
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

struct IntakePending: Codable, Sendable {
    let effect: IntakeEffect
    let subject: String
    let check: IntakeCheck
    let title: String
    let detail: String
    let editor: DraftScope
    let draftDigest: String?
    var uploads: [DraftScope: String] = [:]
    var publicationCount: Int?
}

extension IntakeVisit {
    func verify(_ check: IntakeCheck, original: IntakePending? = nil) async throws {
        try await validate()
        try await check.verify(api)
        try await validate()
        if check.intake != nil { try await verifyMapping(original) }
    }

    func approve(_ title: String, detail: String, check: IntakeCheck, original: IntakePending? = nil) async throws -> Bool {
        try await verify(check, original: original)
        guard owner?.dialogs.confirm(title, detail: detail) == true else { return false }
        try await validate()
        return true
    }

    func hasPending(includeUploads: Bool = false) async throws -> Bool {
        let recorded = try await api.client.featureCommand(for: feature)
        try await validate()
        guard let recorded else {
            pending = nil
            pendingID = nil
            if includeUploads { interrupted = try await interruptedUploads() }
            return !interrupted.isEmpty
        }
        interrupted = [:]
        guard let content = recorded.content else { throw WatchIssue.changed }
        pending = try JSONDecoder().decode(IntakePending.self, from: content)
        pendingID = recorded.id
        return true
    }

    func waiting(_ message: String = "Check the receipt before making another change.") throws -> AdminSnapshot {
        guard pending != nil || !interrupted.isEmpty else { throw WatchIssue.changed }
        state = IntakeState()
        state.start(.receipt)
        uploads = [:]
        state.interruptedUpload = !interrupted.isEmpty
        state.notice = pending?.title ?? "Interrupted file upload"
        return try show(.pending, message)
    }

    func submit(_ request: IntakeRequest, approved: Bool = false) async throws -> AdminSnapshot {
        guard let scope else { throw ClientError.revoked }
        let check = try IntakeCheck(state)
        if !approved {
            guard try await approve(request.title, detail: request.detail, check: check)
            else { return try show(.cancelled, "Cancelled.") }
        }
        try await validate()
        var record = try IntakePending(effect: request.effect, subject: request.subject, check: check, title: request.title,
                                       detail: request.detail, editor: state.editor(project: api.project), draftDigest: state.savedDraft)
        if request.effect == .preview && state.input == .files {
            for upload in uploads.values { record.uploads.merge(upload.receipts) { first, _ in first } }
        }
        record.publicationCount = state.publication?.items.count
        let retained = try CommandFeature(scope: feature, content: JSONEncoder().encode(record))
        let action = try command(record, request.fields)
        let result = try await action.send(using: api.client, scope: scope, feature: retained)
        return try await receive(result, record: record)
    }

    private func command(_ record: IntakePending, _ fields: [String: WatchValue]) throws -> OwnerAction {
        try OwnerAction(record.effect.rawValue, project: api.project, subject: record.subject, fields: fields) { [weak self] in
            guard let self else { throw ClientError.revoked }
            try await self.verify(record.check, original: record)
        }
    }

    func recover(retry: Bool) async throws -> AdminSnapshot {
        guard let pending, let saved = try await api.client.featureCommand(for: feature),
              saved.id.opaqueID == pendingID.opaqueID, let content = saved.content else { throw WatchIssue.changed }
        try await validate()
        let record = try JSONDecoder().decode(IntakePending.self, from: content)
        guard record.effect == pending.effect, record.subject.opaqueID == pending.subject.opaqueID,
              record.editor == pending.editor else { throw WatchIssue.changed }
        if retry, try await api.client.answerAbsent(saved.id, at: feature) {
            return try await resend(saved.id, arguments: saved.arguments, record: record)
        }
        return try await checkReceipt(saved.id, arguments: saved.arguments, record: record)
    }

    private func resend(_ id: String, arguments: Data, record: IntakePending) async throws -> AdminSnapshot {
        guard let scope else { throw ClientError.stale }
        guard try await approve("Retry " + record.title, detail: record.detail, check: record.check, original: record)
        else { return try waiting("Retry cancelled. The result still needs checking.") }
        let body = try JSONDecoder().decode(WatchValue.self, from: arguments)
        guard body["project_id"].string.opaqueID == api.project.opaqueID else { throw WatchIssue.changed }
        let original = try command(record, body.fields)
        let result = try await original.retry(id, using: api.client, scope: scope, feature: feature)
        return try await receive(result, record: record)
    }

    private func checkReceipt(_ id: String, arguments: Data, record: IntakePending) async throws -> AdminSnapshot {
        guard let receipt = try await api.client.recoverCommand(id, retiringAbsence: true) else {
            return try await resolveAbsence(record, arguments: arguments)
        }
        let result = try await OwnerResult.observe(receipt, feature: feature, using: api.client)
        return try await receive(result, record: record)
    }

    private func receive(_ result: OwnerResult, record: IntakePending) async throws -> AdminSnapshot {
        try await validate()
        guard case .committed(let id, let data) = result else {
            guard try await hasPending() else { throw WatchIssue.changed }
            return try waiting()
        }
        let saved = try await api.client.featureCommand(for: feature)
        guard saved?.id.opaqueID == id.opaqueID, data["project_id"].string.opaqueID == api.project.opaqueID
        else { throw WatchIssue.changed }
        try await validate()
        let returned = try data.requiredText("id")
        try verifyReceipt(record, data: data, returned: returned)
        try await retire(record, id: id)
        pending = nil
        pendingID = nil
        uploads = [:]
        try await validate()
        owner?.changed()
        try await install(record, returned: returned)
        return try show(.recorded, record.title + " · Recorded")
    }

    private func verifyReceipt(_ record: IntakePending, data: WatchValue, returned: String) throws {
        switch record.effect {
        case .createType, .starter: break
        case .round:
            guard data["type_id"].string.opaqueID == record.subject.opaqueID else { throw WatchIssue.changed }
        case .item, .preview:
            guard data["round_id"].string.opaqueID == record.subject.opaqueID else { throw WatchIssue.changed }
        case .publish: try verifyPublication(record, data: data, returned: returned)
        default:
            guard returned.opaqueID == record.subject.opaqueID else { throw WatchIssue.changed }
        }
    }

    private func verifyPublication(_ record: IntakePending, data: WatchValue, returned: String) throws {
        guard let count = record.publicationCount, returned.opaqueID == record.subject.opaqueID,
              data["state"].string == "open", data["manifest"]["id"].string?.isEmpty == false,
              EvidenceTarget.isDigest(data["manifest"]["digest"].string), data["manifest"]["item_count"].integer == Int64(count)
        else { throw WatchIssue.changed }
    }

    private func retire(_ record: IntakePending, id: String) async throws {
        for (target, command) in record.uploads {
            try await validate()
            if try await api.client.featureCommand(for: target)?.id.opaqueID == command.opaqueID {
                try await api.client.retireFeature(target, commandID: command)
            }
        }
        try await validate()
        guard let scope else { throw ClientError.revoked }
        if let saved = record.draftDigest {
            _ = try await api.client.replaceIntakeDraft(nil, at: record.editor, in: scope, matching: saved)
        }
        try await api.client.retireFeature(feature, commandID: id)
    }

    private func install(_ record: IntakePending, returned: String) async throws {
        switch record.effect {
        case .preview, .revise, .confirm, .capture:
            guard let round = record.check.round?.id else { throw WatchIssue.changed }
            if state.types.isEmpty { try await home() }
            try await direct(round)
            try await loadPlan(returned, offset: state.offset)
        case .starter, .createType, .reviseType, .adopt, .retire, .restore:
            try await home(type: returned)
        case .round: try await home(type: record.subject, round: returned)
        default: try await home(type: record.check.type?.id, round: record.check.round?.id)
        }
    }
}
