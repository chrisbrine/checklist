import Foundation
private extension HTTPReply {
    var ownerProofRefusal: ClientError? {
        guard isAuthoritative(403, "OWNER_PROOF_REFUSED"), let envelope = (try? JSONSerialization.jsonObject(with: body)) as? [String: Any],
              envelope["command_id"] == nil, envelope["command_outcome"] == nil, let error = envelope["error"] as? [String: Any] else { return nil }
        let details = error["details"] as? [String: Any]
        let reason = (details?["reason"] as? String) ?? (error["reason"] as? String) ?? (error["message"] as? String)
        return .ownerProofRefused(reason.flatMap { $0.isEmpty ? nil : $0 })
    }
}
extension ChecklistClient {
    @TaskLocal package static var checkPresentation: (@Sendable (InstallationScope) throws -> Void)?
    @TaskLocal package static var bindAdmission: (@Sendable (OwnerIntent, String, String, InstallationScope) async throws -> OwnerIntent)?
    public func pendingCommandIDs(awaitingReceiptOnly: Bool = false, includeSettledFeatures: Bool = false) throws -> [String] {
        guard let scope = binding?.scope else { return [] }
        return try journal(scope).commands.filter { ($0.settled != true || includeSettledFeatures && $0.feature != nil) && (!awaitingReceiptOnly || !$0.hasTerminalReceipt) }.map(\.admission.command_id)
    }
    public func featureCommand(for target: DraftScope) throws -> (id: String, content: Data?, arguments: Data)? {
        try checkJournalTarget(target)
        guard let scope = binding?.scope else { throw ClientError.pairingRequired }
        return try journal(scope).commands.first { $0.feature?.scope == target }.map { ($0.admission.command_id, $0.feature?.content, $0.intent.arguments) }
    }
    package func pendingFeature(for id: String) throws -> (method: String, scope: DraftScope, arguments: Data)? {
        try ensureOpen()
        guard let scope = binding?.scope, let cmd = try journal(scope).commands.first(where: { $0.admission.command_id.opaqueID == id.opaqueID }),
              let feature = cmd.feature, feature.content != nil else { return nil }
        try checkJournalTarget(feature.scope)
        return (cmd.intent.method, feature.scope, cmd.intent.arguments)
    }
    func exactFeatureCommand(_ intent: OwnerIntent, scope: InstallationScope) throws -> String {
        try checkJournalTarget(intent.target)
        guard binding?.scope == scope, let command = try journal(scope).commands.first(where: { $0.feature?.scope == intent.target }),
              command.feature == CommandFeature(scope: intent.target), try command.intent.matches(intent) else { throw ClientError.stale }
        return command.admission.command_id
    }
    func retireExactTerminalFeature(_ intent: OwnerIntent, commandID: String, scope: InstallationScope) throws {
        guard binding?.scope == scope, !commandFlights.contains(commandID.opaqueID) else { throw ClientError.stale }
        try retireFeature(intent.target, commandID: commandID, removeDraft: false) { command in
            try command.hasTerminalReceipt && command.feature == CommandFeature(scope: intent.target) && command.intent.matches(intent)
        }
    }
    public func retireFeature(_ target: DraftScope, commandID: String, removeDraft: Bool = false) throws {
        try retireFeature(target, commandID: commandID, removeDraft: removeDraft) { $0.hasTerminalReceipt }
    }
    private func retireFeature(_ target: DraftScope, commandID: String, removeDraft: Bool, when canRetire: (Journal.Command) throws -> Bool) throws {
        try checkJournalTarget(target)
        guard let scope = binding?.scope else { throw ClientError.pairingRequired }
        var value = try journal(scope)
        guard let index = value.commands.firstIndex(where: { $0.feature?.scope == target }),
              value.commands[index].admission.command_id.opaqueID == commandID.opaqueID, try canRetire(value.commands[index]) else { throw ClientError.stale }
        value.commands.remove(at: index)
        if removeDraft { value.drafts.removeAll { $0.target == target } }
        try save(value, scope: scope)
    }
    private static let mediaDecisions = ["media_decide", "media_adopt_suggestion"]
    /// A media decision leaves only with the server's own word that it holds no such command.
    private func retireSuperseded(_ target: DraftScope, commandID id: String, absence reply: HTTPReply) throws {
        let methods = ["media_context_approve", "media_context_reconcile"] + (reply.isAuthoritativeCommandAbsence ? Self.mediaDecisions : [])
        try retireFeature(target, commandID: id, removeDraft: false) { !commandFlights.contains(id.opaqueID) && !$0.hasTerminalReceipt && $0.feature?.content != nil && methods.contains($0.intent.method) }
    }
    package func retiredExpiredCommand(_ id: String) -> Bool { retiredExpired.contains(id.opaqueID) }
    /// An authoritative 410 proves the server held this media decision and expired its receipt.
    private func retireExpired(_ command: Journal.Command, reply: HTTPReply) {
        let id = command.admission.command_id
        guard reply.isAuthoritative(410, "COMMAND_RESULT_EXPIRED"), let feature = command.feature, feature.content != nil, Self.mediaDecisions.contains(command.intent.method),
              (try? retireFeature(feature.scope, commandID: id, removeDraft: false) { !commandFlights.contains($0.admission.command_id.opaqueID) }) != nil else { return }
        if retiredExpired.count >= 64 { retiredExpired.removeAll() }; retiredExpired.insert(id.opaqueID)
    }
    func checkJournalTarget(_ target: DraftScope) throws {
        try ensureOpen(); guard target.projectID.map({ !deniedProjects.contains($0.opaqueID) }) != false else { throw ClientError.revoked }
    }
    private func checkConflict(_ intent: OwnerIntent, feature: CommandFeature?, in journal: Journal) throws {
        guard let existing = journal.commands.first(where: { $0.intent.target == intent.target || (feature != nil && $0.feature?.scope == feature?.scope) }) else { return }
        if existing.feature != nil || feature != nil { guard try existing.intent.matches(intent), existing.feature == feature else { throw ClientError.stale } }
        throw ClientError.outcomeUnknown(existing.admission.command_id)
    }
    private func bindAdmitted(_ intent: OwnerIntent, _ admission: Admission, _ scope: InstallationScope) async throws -> OwnerIntent {
        guard let bind = Self.bindAdmission else { return intent }
        guard let token = admission.command_admission else { throw ClientError.invalidResponse }
        let final = try await bind(intent, admission.command_id, token, scope)
        guard (final.method, final.target, final.route, final.isEnrollment, final.idInBody, final.pathArgumentNames)
            == (intent.method, intent.target, intent.route, intent.isEnrollment, intent.idInBody, intent.pathArgumentNames) else { throw ClientError.invalidRequest }
        _ = try final.parts(); return final
    }
    public func sendOwnerCommand(_ intent: OwnerIntent, feature: CommandFeature? = nil, verifyTarget: @Sendable () async throws -> Void) async throws -> CommandReceipt {
        guard live, let scope = binding?.scope else { throw ClientError.stale }
        _ = try intent.parts()
        if let feature, feature.scope.projectID.opaqueID != intent.target.projectID.opaqueID || !(1...512).contains(feature.scope.form.utf8.count) || intent.isEnrollment { throw ClientError.invalidRequest }
        try await verifyTarget(); try await verifyCurrentAuthority()
        guard live, binding?.scope == scope else { throw ClientError.stale }
        try Self.checkPresentation?(scope); try checkConflict(intent, feature: feature, in: journal(scope))
        let reply = try await post(["v1", "command-admissions"], token: token()); noteRefusal(reply.response.statusCode, project: nil); try reply.validate()
        guard reply.noStore, reply.response.mimeType == "application/json" else { throw ClientError.invalidResponse }
        try CanonicalJSON.validate(reply.body); let admission = try JSONDecoder().decode(Admission.self, from: reply.body); try admission.validate(); try ensureOpen()
        var record = Journal.Command(admission: admission, intent: try await bindAdmitted(intent, admission, scope), feature: feature)
        if record.isLinkedMediaDecision { record.decisionReceipt = .awaitingLookup }
        return try await submit(record, scope: scope, firstSend: true, verifyTarget: verifyTarget)
    }
    package func pendingMediaApplies(project: String) throws -> [(command: String, arguments: Data, inFlight: Bool)] {
        try journal(currentProjectScope(project)).commands.compactMap { entry in
            guard !entry.hasTerminalReceipt, entry.feature == nil, entry.intent.method == "media_bulk_apply", entry.intent.target.projectID.opaqueID == project.opaqueID else { return nil }
            return (entry.admission.command_id, entry.intent.arguments, commandFlights.contains(entry.admission.command_id.opaqueID))
        }
    }
    private func reservedMediaIntent(_ project: String, _ operation: String, _ chunk: String) throws -> OwnerIntent {
        OwnerIntent(method: "media_bulk_apply", target: .init(projectID: project, form: "media-bulk:\(operation):\(chunk)"),
                    arguments: try JSONEncoder().encode(["project_id": project, "operation_id": operation, "chunk_id": chunk]),
                    bodyFields: .init(commandID: true, projectID: true))
    }
    package func recoverReservedMediaChunk(project: String, operation: String, chunk: String, commandID: String, retiringAbsence: Bool) async throws -> CommandReceipt? {
        try requireOriginalIntent(commandID, matches: reservedMediaIntent(project, operation, chunk))
        return try await recoverCommand(commandID, retiringAbsence: retiringAbsence)
    }
    package func sendReservedMediaChunk(project: String, operation: String, chunk: String, commandID: String, verifyTarget: @Sendable () async throws -> Void) async throws -> CommandReceipt {
        guard !project.isEmpty, operation.isWireUUID, chunk.isWireUUID, commandID.isWireUUID else { throw ClientError.invalidRequest }
        guard live, let scope = binding?.scope else { throw ClientError.stale }
        let intent = try reservedMediaIntent(project, operation, chunk)
        try await verifyCurrentAuthority()
        guard live, binding?.scope == scope else { throw ClientError.stale }
        let saved = try journal(scope)
        if saved.commands.contains(where: { $0.admission.command_id.opaqueID == commandID.opaqueID }) { return try await retryOwnerCommand(commandID, matching: intent, verifyTarget: verifyTarget) }
        try checkConflict(intent, feature: nil, in: saved)
        return try await submit(.init(admission: Admission(command_id: commandID, command_admission: nil), intent: intent), scope: scope, firstSend: true, verifyTarget: verifyTarget)
    }
    public func recoverCommand(_ id: String, retiringSuperseded target: DraftScope? = nil, retiringAbsence: Bool = false) async throws -> CommandReceipt? {
        try await recoverCommand(id, retiringSuperseded: target, rejectedCutoverOperation: nil, retiringAbsence: retiringAbsence)
    }
    func recoverRejectedCutoverCommand(_ id: String, operation: String) async throws -> CommandReceipt? {
        guard operation.isWireUUID else { throw ClientError.invalidRequest }
        return try await recoverCommand(id, retiringSuperseded: nil, rejectedCutoverOperation: operation, retiringAbsence: false)
    }
    private func retireOn404(_ id: String, target: DraftScope?, retiringAbsence: Bool, reply: HTTPReply, scope: InstallationScope) throws {
        if let target { try retireSuperseded(target, commandID: id, absence: reply) }
        else if retiringAbsence {
            guard reply.isAuthoritativeCommandAbsence, !commandFlights.contains(id.opaqueID) else { throw ClientError.outcomeUnknown(id) }
            var value = try journal(scope); value.commands.removeAll { $0.admission.command_id.opaqueID == id.opaqueID && !$0.hasTerminalReceipt }
            try save(value, scope: scope)
        }
    }
    private func recoverCommand(_ id: String, retiringSuperseded target: DraftScope?, rejectedCutoverOperation: String?, retiringAbsence: Bool) async throws -> CommandReceipt? {
        try ensureOpen()
        guard id.isWireUUID, let scope = binding?.scope,
              let command = try journal(scope).commands.first(where: { $0.admission.command_id.opaqueID == id.opaqueID }) else { throw ClientError.invalidRequest }
        try checkJournalTarget(command.intent.target); try await verifyCurrentAuthority()
        let reply = try await fetchCommandReply(id), status = reply.response.statusCode
        try checkJournalTarget(command.intent.target)
        if rejectedCutoverOperation == nil, let rejection = CommandReceipt.revocationRejection(reply, for: command) {
            try finish(rejection, scope: scope); return rejection
        }
        noteRefusal(status, project: command.intent.target.projectID)
        if status == 404 && (command.intent != CutoverBackup.intent || reply.isAuthoritativeCommandAbsence) {
            try retireOn404(id, target: target, retiringAbsence: retiringAbsence, reply: reply, scope: scope)
            return nil
        }
        retireExpired(command, reply: reply)
        if [401, 404, 410].contains(status) { try reply.validate() }
        let receipt: CommandReceipt
        do { receipt = try CommandReceipt(reply: reply, id: id, enrollment: command.intent.isEnrollment) }
        catch where status == 403 { throw ClientError.outcomeUnknown(id) }
        if let rejectedCutoverOperation {
            guard receipt.outcome == "rejected", receipt.operationID.opaqueID == rejectedCutoverOperation.opaqueID,
                  reply.isAuthoritative(409, "OBJECT_EFFECT_UNPROVED") else { throw ClientError.stale }
        }
        if receipt.terminal { try finish(receipt, scope: scope) }
        return receipt
    }
    public func retryOwnerCommand(_ id: String, matching intent: OwnerIntent? = nil, verifyTarget: @Sendable () async throws -> Void) async throws -> CommandReceipt {
        if let intent { try requireOriginalIntent(id, matches: intent) }
        if let receipt = try await recoverCommand(id), receipt.outcome != "unknown" || intent == CutoverBackup.intent { return receipt }
        guard live, let scope = binding?.scope, let command = try journal(scope).commands.first(where: { $0.admission.command_id.opaqueID == id.opaqueID }),
              !command.hasTerminalReceipt, intent != nil || command.feature == nil else { throw ClientError.stale }
        return try await submit(command, scope: scope, firstSend: false, verifyTarget: verifyTarget)
    }
    func requireOriginalIntent(_ id: String, matches intent: OwnerIntent) throws {
        guard let scope = binding?.scope, let command = try journal(scope).commands.first(where: { $0.admission.command_id.opaqueID == id.opaqueID }),
              try command.intent.matches(intent) else { throw ClientError.stale }
    }
    private func submit(_ record: Journal.Command, scope: InstallationScope, firstSend: Bool, verifyTarget: @Sendable () async throws -> Void) async throws -> CommandReceipt {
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
        try recordPendingSubmission(record, scope: scope, firstSend: firstSend)
        let reply = try await exchangeSubmission(request, id: id, stamp: stamp)
        if let refusal = reply.ownerProofRefusal {
            if firstSend { try removePendingSubmission(id: id, scope: scope) }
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

    private func recordPendingSubmission(_ record: Journal.Command, scope: InstallationScope, firstSend: Bool) throws {
        // Presence and target checks can suspend. Reserve the form and persist the
        // exact admission only when the execution request is ready to send.
        var pending = try journal(scope)
        if firstSend {
            try checkConflict(record.intent, feature: record.feature, in: pending)
            pending.commands.append(record); try save(pending, scope: scope)
            NotificationCenter.default.post(name: Self.ownerCommandChanged, object: self)
        } else {
            let existing = pending.commands.first { $0.intent.target == record.intent.target }
            guard let existing, existing.admission.command_id.opaqueID == record.admission.command_id.opaqueID,
                  !existing.hasTerminalReceipt else { throw ClientError.stale }
        }
    }

    private func exchangeSubmission(_ request: URLRequest, id: String, stamp: UUID) async throws -> HTTPReply {
        do {
            let reply = try await http.exchange(request)
            try checkStamp(stamp)
            return reply
        } catch { throw ClientError.outcomeUnknown(id) }
    }

    private func removePendingSubmission(id: String, scope: InstallationScope) throws {
        // A retry's refusal leaves the earlier send unresolved.
        var pending = try journal(scope)
        pending.commands.removeAll { $0.admission.command_id.opaqueID == id.opaqueID }
        try save(pending, scope: scope)
    }
    private func commandDigest(method: String, project: String?, normalized: Data) throws -> String {
        let projectJSON = try project.map { try JSONEncoder().encode($0) } ?? Data("null".utf8)
        var logical = Data("{\"method\":".utf8)
        logical.append(try JSONEncoder().encode(method)); logical.append(Data(",\"project_id\":".utf8))
        logical.append(projectJSON); logical.append(Data(",\"args\":".utf8)); logical.append(normalized); logical.append(125)
        return try CanonicalJSON.encode(logical).sha256
    }
    private func finish(_ receipt: CommandReceipt, scope: InstallationScope) throws {
        var value = try journal(scope)
        guard let index = value.commands.firstIndex(where: { $0.admission.command_id.opaqueID == receipt.id.opaqueID }),
              !value.commands[index].hasTerminalReceipt else { return }
        let intent = value.commands[index].intent
        if value.commands[index].feature == nil { value.commands.remove(at: index) }
        else if value.commands[index].isLinkedMediaDecision, let outcome = Journal.MediaDecisionReceipt(rawValue: receipt.outcome) { value.commands[index].decisionReceipt = outcome }
        else { value.commands[index].decisionReceipt = nil; value.commands[index].settled = true }
        try save(value, scope: scope)
        NotificationCenter.default.post(name: Self.ownerCommandChanged, object: self)
        if receipt.outcome != "rejected" { invalidateProjections(forCommitted: intent) }
    }
}
extension ChecklistClient {
    private struct SignedPostSpec {
        let method: String, path: [String], id: String, project: String?, normalized: Data, admission: String?
    }
    /// Sends an owner-signed, non-journaled POST (`no-store` JSON reply) for ephemeral integration setup.
    public func sendEphemeralOwnerPost(method: String, path: [String], body: Data) async throws -> Data {
        guard live, let service, let scope = binding?.scope else { throw ClientError.stale }
        let canonical = try CanonicalJSON.encode(body), stamp = authorityStamp
        let spec = SignedPostSpec(method: method, path: path, id: UUID().uuidString.lowercased(), project: nil, normalized: canonical, admission: nil)
        var request = try await signedOwnerRequest(spec, scope: scope, service: service, stamp: stamp) {}
        request.httpBody = canonical
        let reply = try await http.exchange(request, limit: 256 * 1024)
        try checkStamp(stamp)
        if let refusal = reply.ownerProofRefusal { throw refusal }
        noteRefusal(reply.response.statusCode, project: nil); try reply.validate()
        guard reply.noStore, reply.response.mimeType == "application/json" else { throw ClientError.invalidResponse }
        try CanonicalJSON.validate(reply.body)
        return reply.body
    }
    private func prepareSubmission(_ record: Journal.Command, scope: InstallationScope, service: ServiceIdentity, stamp: UUID, verifyTarget: @Sendable () async throws -> Void) async throws -> URLRequest {
        let intent = record.intent, id = record.admission.command_id, fields = try intent.parts()
        let spec = SignedPostSpec(method: intent.method, path: intent.route ?? ["v1", "commands", intent.method], id: id,
                                  project: intent.target.projectID, normalized: fields.normalized, admission: record.admission.command_admission)
        var request = try await signedOwnerRequest(spec, scope: scope, service: service, stamp: stamp, verifyTarget: verifyTarget)
        if intent.idInBody {
            guard var body = try JSONSerialization.jsonObject(with: fields.wire) as? [String: Any] else { throw ClientError.invalidRequest }
            body["command_id"] = id; request.httpBody = try JSONSerialization.data(withJSONObject: body)
        } else { request.httpBody = fields.wire }
        return request
    }
    private func signedOwnerRequest(_ spec: SignedPostSpec, scope: InstallationScope, service: ServiceIdentity, stamp: UUID, verifyTarget: @Sendable () async throws -> Void) async throws -> URLRequest {
        let digest = try commandDigest(method: spec.method, project: spec.project, normalized: spec.normalized)
        var challengeFields = ["method": spec.method, "command_id": spec.id, "payload_sha256": digest]
        challengeFields["project_id"] = spec.project
        let challengeReply = try await post(["v1", "auth", "owner", "challenges"], fields: challengeFields, token: token())
        try checkStamp(stamp); noteRefusal(challengeReply.response.statusCode, project: spec.project)
        let challenge = try challengeReply.privateData(SigningChallenge.self)
        let proof = try challenge.message(at: origin, service: service, purpose: "owner_command", method: spec.method,
                                          binding: .init(issuer: scope.issuer, generation: scope.issuerGeneration, project: spec.project, command: spec.id, digest: digest))
        let signer = try await authorizeOwnerSigning()
        try checkStamp(stamp); try await verifyTarget(); try checkStamp(stamp)
        guard live, spec.project.map({ !deniedProjects.contains($0.opaqueID) }) != false else { throw ClientError.stale }
        try Self.checkPresentation?(scope)
        let accessToken = try token(), signature = try encodedSignature(for: proof.data, using: signer)
        var request = try http.request("POST", spec.path, token: accessToken)
        request.setValue("application/json", forHTTPHeaderField: "Content-Type"); request.setValue(spec.id, forHTTPHeaderField: "Checklist-Command-Id")
        if let admission = spec.admission { request.setValue(admission, forHTTPHeaderField: "Checklist-Command-Admission") }
        request.setValue(scope.issuer, forHTTPHeaderField: "Checklist-Device-Id"); request.setValue(challenge.challenge_id, forHTTPHeaderField: "Checklist-Challenge-Id")
        request.setValue(signature, forHTTPHeaderField: "Checklist-Signature")
        return request
    }
}
