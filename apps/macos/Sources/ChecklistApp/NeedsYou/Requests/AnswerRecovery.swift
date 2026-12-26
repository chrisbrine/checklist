import ChecklistOwner
import Foundation

extension RequestDesk {
    func restoreCommands(_ form: OwnerRequest) async throws {
        let link = try await client.featureCommand(for: form.draftScope)
        guard form.draftScope == request?.draftScope else { throw WatchIssue.changed }
        if let link { result = .pending(link.id) }
        let older = try await client.earlierRequestCommands(target.request, excluding: form.draftScope)
        for (id, feature) in older {
            try? await settleEarlier(id, feature)
        }
    }

    private func settleEarlier(_ id: String, _ feature: CommandFeature) async throws {
        guard let bytes = feature.content, let installation else { throw WatchIssue.changed }
        let sent = try JSONDecoder().decode(SentFields.self, from: bytes)
        let receipt = try await OwnerResult.recoverFeature(id, target: feature.scope, using: client)
        guard case .committed = receipt, try await client.currentScope() == installation else { return }
        if !["snooze", "unsnooze"].contains(sent.verb) {
            try await client.updateDraft(feature.scope) { data in
                guard let data else { return nil }
                var previous = try JSONDecoder().decode(RequestDraft.self, from: data)
                sent.clear(&previous)
                return previous.isEmpty ? nil : try JSONEncoder().encode(previous)
            }
        }
        try await client.retireFeature(feature.scope, commandID: id)
    }

    func original(content: Data?, arguments: Data, form: OwnerRequest) throws -> AnswerPlan {
        guard let content, fresh, !changed, !draft.history.unresolved else { throw WatchIssue.changed }
        let sent = try JSONDecoder().decode(SentFields.self, from: content)
        let args = try JSONDecoder().decode(WatchValue.self, from: arguments)
        var original = draft
        if let question = form.short, let answer = args["answers"].array.first {
            let id = answer["result"].string ?? answer["option_ids"].array.first?.string
            if let id { original.chooseOption(id.opaqueID, for: question.id.opaqueID, multiple: false, selected: false) }
        }
        guard let response = RequestResponse(rawValue: sent.verb) else { throw WatchIssue.changed }
        let action = try form.action(response, draft: original, inspected: inspected, client: client)
        let plan = AnswerPlan(version: version, response: response, action: action, draft: original)
        guard action.intent.arguments == arguments, try AnswerStatement(plan, for: form).arguments == args else {
            throw WatchIssue.changed
        }
        return plan
    }

    func reserveRetry(_ id: String, _ plan: AnswerPlan) throws -> AnswerPermission {
        guard let installation, fresh, !changed, !sending, result == .pending(id),
              retry?.version == version, plan.version == version,
              retry?.action.intent == plan.action.intent else { throw WatchIssue.changed }
        let permit = AnswerPermission(installation)
        permission = permit
        sending = true
        return permit
    }

    func retryOriginal(_ id: String, _ plan: AnswerPlan, _ permit: AnswerPermission) async throws -> RequestCommitOutcome? {
        defer { permission = nil; sending = false }
        guard permit === permission, let installation, let request,
              let link = try await client.featureCommand(for: request.draftScope),
              link.id == id, link.arguments == plan.action.intent.arguments,
              try await client.answerAbsent(id, at: request.draftScope) else { throw WatchIssue.changed }
        try permit.check(installation)
        let receipt = try await ChecklistClient.$checkPresentation.withValue(permit.check) {
            try await plan.action.retry(id, using: client, scope: installation, feature: request.draftScope)
        }
        retry = nil
        return try await apply(receipt, content: link.content, for: request)
    }
}
