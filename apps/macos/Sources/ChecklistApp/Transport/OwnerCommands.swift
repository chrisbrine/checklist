import Foundation

private extension HTTPReply {
    var ownerProofRefusal: ClientError? {
        guard response.statusCode == 403, response.mimeType == "application/json", noStore,
              (try? CanonicalJSON.validate(body)) != nil,
              let envelope = (try? JSONSerialization.jsonObject(with: body)) as? [String: Any],
              envelope["command_id"] == nil, envelope["command_outcome"] == nil,
              let error = envelope["error"] as? [String: Any],
              error["code"] as? String == "OWNER_PROOF_REFUSED" else {
            return nil
        }
        let details = error["details"] as? [String: Any]
        let reason = (details?["reason"] as? String) ?? (error["reason"] as? String) ?? (error["message"] as? String)
        return .ownerProofRefused(reason.flatMap { $0.isEmpty ? nil : $0 })
    }
}

extension ChecklistClient {
    /// By default, includes linked media decisions waiting for feature acknowledgement.
    public func pendingCommandIDs(awaitingReceiptOnly: Bool = false) throws -> [String] {
        guard let scope = binding?.scope else { return [] }
        return try journal(scope).commands.filter {
            $0.settled != true && (!awaitingReceiptOnly || !$0.hasTerminalReceipt)
        }.map(\.admission.command_id)
    }

    public func featureCommand(for target: DraftScope) throws -> (id: String, content: Data?)? {
        try checkJournalTarget(target)
        guard let scope = binding?.scope else { throw ClientError.pairingRequired }
        return try journal(scope).commands.first { $0.feature?.scope == target }
            .map { ($0.admission.command_id, $0.feature?.content) }
    }

    func exactFeatureCommand(_ intent: OwnerIntent, scope: InstallationScope) throws -> String {
        try checkJournalTarget(intent.target)
        guard binding?.scope == scope,
              let command = try journal(scope).commands.first(where: { $0.feature?.scope == intent.target }),
              command.feature == CommandFeature(scope: intent.target),
              try command.intent.matches(intent)
        else { throw ClientError.stale }
        return command.admission.command_id
    }

    func retireExactTerminalFeature(_ intent: OwnerIntent, commandID: String, scope: InstallationScope) throws {
        guard binding?.scope == scope, !commandFlights.contains(commandID.opaqueID)
        else { throw ClientError.stale }
        try retireFeature(intent.target, commandID: commandID, removeDraft: false) { command in
            guard command.hasTerminalReceipt, command.feature == CommandFeature(scope: intent.target)
            else { return false }
            return try command.intent.matches(intent)
        }
    }

    public func retireFeature(_ target: DraftScope, commandID: String, removeDraft: Bool = false) throws {
        try retireFeature(target, commandID: commandID, removeDraft: removeDraft) { $0.hasTerminalReceipt }
    }

    private func retireFeature(_ target: DraftScope, commandID: String, removeDraft: Bool,
                               when canRetire: (Journal.Command) throws -> Bool) throws {
        try checkJournalTarget(target)
        guard let scope = binding?.scope else { throw ClientError.pairingRequired }
        var value = try journal(scope)
        guard let index = value.commands.firstIndex(where: { $0.feature?.scope == target }),
              value.commands[index].admission.command_id.opaqueID == commandID.opaqueID,
              try canRetire(value.commands[index]) else { throw ClientError.stale }
        value.commands.remove(at: index)
        if removeDraft { value.drafts.removeAll { $0.target == target } }
        try save(value, scope: scope)
    }

    func checkJournalTarget(_ target: DraftScope) throws {
        try ensureOpen()
        guard target.projectID.map({ !deniedProjects.contains($0.opaqueID) }) != false else { throw ClientError.revoked }
    }

    private func checkConflict(_ intent: OwnerIntent, feature: CommandFeature?, in journal: Journal) throws {
        guard let existing = journal.commands.first(where: {
            $0.intent.target == intent.target || (feature != nil && $0.feature?.scope == feature?.scope)
        }) else { return }
        if existing.feature != nil || feature != nil {
            guard try existing.intent.matches(intent), existing.feature == feature else { throw ClientError.stale }
        }
        throw ClientError.outcomeUnknown(existing.admission.command_id)
    }

    /// Confirm the exact form in the caller, then supply fresh target checks on every send.
    public func sendOwnerCommand(
        _ intent: OwnerIntent, feature: CommandFeature? = nil, verifyTarget: @Sendable () async throws -> Void
    ) async throws -> CommandReceipt {
        guard live, let scope = binding?.scope else { throw ClientError.stale }
        _ = try intent.parts()
        if let feature {
            guard feature.scope.projectID.opaqueID == intent.target.projectID.opaqueID,
                  (1...512).contains(feature.scope.form.utf8.count), !intent.isEnrollment else { throw ClientError.invalidRequest }
        }
        try await verifyTarget()
        try await verifyCurrentAuthority()
        guard live, binding?.scope == scope else { throw ClientError.stale }
        try checkConflict(intent, feature: feature, in: journal(scope))
        let token = try token()
        let reply = try await post(["v1", "command-admissions"], token: token)
        noteRefusal(reply.response.statusCode, project: nil)
        try reply.validate()
        guard reply.noStore, reply.response.mimeType == "application/json" else { throw ClientError.invalidResponse }
        try CanonicalJSON.validate(reply.body)
        let admission = try JSONDecoder().decode(Admission.self, from: reply.body)
        try admission.validate()
        try ensureOpen()
        var record = Journal.Command(admission: admission, intent: intent, feature: feature)
        // Reserve space at admission so recording the receipt cannot grow the journal.
        if record.isLinkedMediaDecision { record.decisionReceipt = .awaitingLookup }
        return try await submit(record, scope: scope, firstSend: true, verifyTarget: verifyTarget)
    }

    package func sendReservedMediaChunk(
        project: String, operation: String, chunk: String, commandID: String,
        verifyTarget: @Sendable () async throws -> Void
    ) async throws -> CommandReceipt {
        guard !project.isEmpty, operation.isWireUUID, chunk.isWireUUID, commandID.isWireUUID else {
            throw ClientError.invalidRequest
        }
        guard live, let scope = binding?.scope else { throw ClientError.stale }
        let fields = ["project_id": project, "operation_id": operation, "chunk_id": chunk]
        let intent = OwnerIntent(method: "media_bulk_apply", target: .init(projectID: project, form: "media-bulk:\(operation):\(chunk)"),
                                 arguments: try JSONEncoder().encode(fields),
                                 bodyFields: .init(commandID: true, projectID: true))
        try await verifyCurrentAuthority()
        guard live, binding?.scope == scope else { throw ClientError.stale }
        let saved = try journal(scope)
        if saved.commands.contains(where: { $0.admission.command_id.opaqueID == commandID.opaqueID }) {
            return try await retryOwnerCommand(commandID, matching: intent, verifyTarget: verifyTarget)
        }
        try checkConflict(intent, feature: nil, in: saved)
        let record = Journal.Command(admission: Admission(command_id: commandID, command_admission: nil), intent: intent)
        return try await submit(record, scope: scope, firstSend: true, verifyTarget: verifyTarget)
    }

    /// A 404 leaves the original intent pending unless a fresh read has superseded its saved context confirmation.
    public func recoverCommand(_ id: String, retiringSupersededContext target: DraftScope? = nil) async throws -> CommandReceipt? {
        try await recoverCommand(id, retiringSupersededContext: target, rejectedCutoverOperation: nil)
    }

    func recoverRejectedCutoverCommand(_ id: String, operation: String) async throws -> CommandReceipt? {
        guard operation.isWireUUID else { throw ClientError.invalidRequest }
        return try await recoverCommand(id, retiringSupersededContext: nil, rejectedCutoverOperation: operation)
    }

    private func recoverCommand(
        _ id: String, retiringSupersededContext target: DraftScope?, rejectedCutoverOperation: String?
    ) async throws -> CommandReceipt? {
        try ensureOpen()
        guard id.isWireUUID, let scope = binding?.scope,
              let command = try journal(scope).commands.first(where: { $0.admission.command_id.opaqueID == id.opaqueID })
        else { throw ClientError.invalidRequest }
        try checkJournalTarget(command.intent.target)
        try await verifyCurrentAuthority()
        let stamp = authorityStamp
        let reply = try await http.exchange(http.request("GET", ["v1", "commands", id], token: token()))
        try checkStamp(stamp)
        try checkJournalTarget(command.intent.target)
        let status = reply.response.statusCode
        noteRefusal(status, project: command.intent.target.projectID)
        if status == 404 && (command.intent != CutoverBackup.intent || reply.isAuthoritativeCommandAbsence) {
            if let target {
                try retireFeature(target, commandID: id, removeDraft: false) {
                    !commandFlights.contains(id.opaqueID) && !$0.hasTerminalReceipt && $0.feature?.content != nil &&
                        ["media_context_approve", "media_context_reconcile"].contains($0.intent.method)
                }
            }
            return nil
        }
        if [401, 404, 410].contains(status) { try reply.validate() }
        let receipt: CommandReceipt
        do {
            receipt = try CommandReceipt(reply: reply, id: id, enrollment: command.intent.isEnrollment)
        } catch where status == 403 {
            throw ClientError.outcomeUnknown(id)
        }
        if let rejectedCutoverOperation {
            guard receipt.terminal, receipt.outcome == "rejected",
                  receipt.operationID.opaqueID == rejectedCutoverOperation.opaqueID,
                  status == 409, reply.response.mimeType == "application/json", reply.noStore,
                  reply.refusalCode == "OBJECT_EFFECT_UNPROVED"
            else { throw ClientError.stale }
        }
        if receipt.terminal { try finish(receipt, scope: scope) }
        return receipt
    }

    /// Retry is an explicit continuation of the exact form, with a new signing challenge
    /// and the saved proof and ID. The caller revalidates the displayed target again.
    public func retryOwnerCommand(
        _ id: String, matching intent: OwnerIntent? = nil, verifyTarget: @Sendable () async throws -> Void
    ) async throws -> CommandReceipt {
        if let intent { try requireOriginalIntent(id, matches: intent) }
        if let receipt = try await recoverCommand(id), receipt.outcome != "unknown" || intent == CutoverBackup.intent { return receipt }
        guard live, let scope = binding?.scope,
              let command = try journal(scope).commands.first(where: { $0.admission.command_id.opaqueID == id.opaqueID })
        else { throw ClientError.stale }
        guard !command.hasTerminalReceipt, intent != nil || command.feature == nil else { throw ClientError.stale }
        return try await submit(command, scope: scope, firstSend: false, verifyTarget: verifyTarget)
    }

    func requireOriginalIntent(_ id: String, matches intent: OwnerIntent) throws {
        guard let scope = binding?.scope,
              let command = try journal(scope).commands.first(where: { $0.admission.command_id.opaqueID == id.opaqueID }),
              try command.intent.matches(intent) else { throw ClientError.stale }
    }

    private func submit(
        _ record: Journal.Command, scope: InstallationScope, firstSend: Bool,
        verifyTarget: @Sendable () async throws -> Void
    ) async throws -> CommandReceipt {
        guard let service, live, binding?.scope == scope else { throw ClientError.stale }
        let id = record.admission.command_id
        guard commandFlights.insert(id.opaqueID).inserted else { throw ClientError.outcomeUnknown(id) }
        defer { commandFlights.remove(id.opaqueID) }
        let intent = record.intent
        let project = intent.target.projectID
        let stamp = authorityStamp
        let request = try await prepareSubmission(
            record, scope: scope, service: service, stamp: stamp, verifyTarget: verifyTarget
        )

        // Presence and target checks can suspend. Reserve the form and persist the
        // exact admission only when the execution request is ready to send.
        var pending = try journal(scope)
        let existing = pending.commands.first { $0.intent.target == intent.target }
        if firstSend {
            try checkConflict(intent, feature: record.feature, in: pending)
            pending.commands.append(record)
            try save(pending, scope: scope)
        } else {
            guard let existing, existing.admission.command_id.opaqueID == id.opaqueID, !existing.hasTerminalReceipt else {
                throw ClientError.stale
            }
        }

        let reply: HTTPReply
        do {
            reply = try await http.exchange(request)
            try checkStamp(stamp)
        } catch {
            throw ClientError.outcomeUnknown(id)
        }
        if let refusal = reply.ownerProofRefusal {
            // A retry's refusal leaves the earlier send unresolved.
            if firstSend {
                var pending = try journal(scope)
                pending.commands.removeAll { $0.admission.command_id.opaqueID == id.opaqueID }
                try save(pending, scope: scope)
            }
            throw refusal
        }
        defer { noteRefusal(reply.response.statusCode, project: project) }
        let receipt: CommandReceipt
        do {
            receipt = try CommandReceipt(reply: reply, id: id, enrollment: intent.isEnrollment, firstSend: firstSend)
        } catch {
            throw await receiptUnavailable(reply, record: record, stamp: stamp, firstSend: firstSend)
        }
        if receipt.outcome == "unknown" { throw ClientError.outcomeUnknown(id) }
        if receipt.terminal { try finish(receipt, scope: scope) }
        return receipt
    }

    private func commandDigest(intent: OwnerIntent, normalized: Data) throws -> String {
        let project = intent.target.projectID
        let projectJSON = try project.map { try JSONEncoder().encode($0) } ?? Data("null".utf8)
        var logical = Data("{\"method\":".utf8)
        logical.append(try JSONEncoder().encode(intent.method))
        logical.append(Data(",\"project_id\":".utf8))
        logical.append(projectJSON)
        logical.append(Data(",\"args\":".utf8))
        logical.append(normalized)
        logical.append(125)
        return try CanonicalJSON.encode(logical).sha256
    }

    private func finish(_ receipt: CommandReceipt, scope: InstallationScope) throws {
        var value = try journal(scope)
        guard let index = value.commands.firstIndex(where: { $0.admission.command_id.opaqueID == receipt.id.opaqueID }),
              !value.commands[index].hasTerminalReceipt else { return }
        if value.commands[index].feature == nil {
            value.commands.remove(at: index)
        } else if value.commands[index].isLinkedMediaDecision,
                  let outcome = Journal.MediaDecisionReceipt(rawValue: receipt.outcome) {
            value.commands[index].decisionReceipt = outcome
        } else {
            value.commands[index].decisionReceipt = nil
            value.commands[index].settled = true
        }
        try save(value, scope: scope)
    }
}

extension ChecklistClient {
    private func prepareSubmission(
        _ record: Journal.Command, scope: InstallationScope, service: ServiceIdentity, stamp: UUID,
        verifyTarget: @Sendable () async throws -> Void
    ) async throws -> URLRequest {
        let intent = record.intent
        let id = record.admission.command_id
        let project = intent.target.projectID
        let fields = try intent.parts()

        let digest = try commandDigest(intent: intent, normalized: fields.normalized)

        var challengeFields = ["method": intent.method, "command_id": id, "payload_sha256": digest]
        challengeFields["project_id"] = project
        let challengeReply = try await post(["v1", "auth", "owner", "challenges"], fields: challengeFields, token: token())
        try checkStamp(stamp)
        noteRefusal(challengeReply.response.statusCode, project: project)
        let challenge = try challengeReply.privateData(SigningChallenge.self)
        let proof = try challenge.message(
            at: origin, service: service, purpose: "owner_command", method: intent.method,
            binding: .init(issuer: scope.issuer, generation: scope.issuerGeneration, project: project, command: id, digest: digest)
        )
        let signature: String
        let accessToken: String
        do {
            let signer = try await authorizeOwnerSigning()
            try checkStamp(stamp)
            try await verifyTarget()
            try checkStamp(stamp)
            guard live, project.map({ !deniedProjects.contains($0.opaqueID) }) != false else { throw ClientError.stale }
            accessToken = try token()
            signature = try encodedSignature(for: proof.data, using: signer)
        }
        let path = intent.route ?? ["v1", "commands", intent.method]
        var request = try http.request("POST", path, token: accessToken)
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue(id, forHTTPHeaderField: "Checklist-Command-Id")
        request.setValue(record.admission.command_admission, forHTTPHeaderField: "Checklist-Command-Admission")
        request.setValue(scope.issuer, forHTTPHeaderField: "Checklist-Device-Id")
        request.setValue(challenge.challenge_id, forHTTPHeaderField: "Checklist-Challenge-Id")
        request.setValue(signature, forHTTPHeaderField: "Checklist-Signature")
        if intent.idInBody {
            guard var body = try JSONSerialization.jsonObject(with: fields.wire) as? [String: Any] else {
                throw ClientError.invalidRequest
            }
            body["command_id"] = id
            request.httpBody = try JSONSerialization.data(withJSONObject: body)
        } else {
            request.httpBody = fields.wire
        }
        return request
    }
}
