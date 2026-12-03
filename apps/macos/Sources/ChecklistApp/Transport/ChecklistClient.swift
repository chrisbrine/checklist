import Foundation

public struct ConnectionProbe: Sendable {
    public let service: ServiceIdentity
    public let bound: Bool
    public let refreshAvailable: Bool
}

public actor ChecklistClient {
    public nonisolated let origin: ServerOrigin
    let http: HTTPS
    let storage: any PrivateStorage
    let device: any DeviceSigning

    var service: ServiceIdentity?
    var binding: OwnerBinding?
    var access: String?
    var accessExpiry: ContinuousClock.Instant?
    var closed = false
    var live = false
    var watching = false
    var reconciliation: OutstandingReconciliation?
    var cache = ProjectionCache()
    var deniedProjects: Set<OpaqueID> = []
    var authorityStamp = UUID()
    var reads: [ProjectionKey: ActiveRead] = [:]

    private var authenticating = false
    private var refreshTask: Task<Void, Error>?

    public init(origin: ServerOrigin, keychainAccessGroup: String) {
        let storage = KeychainStorage(service: "Checklist.remote.owner", accessGroup: keychainAccessGroup)
        self.init(http: HTTPS(origin: origin), storage: storage, device: EnclaveDevice(storage: storage))
    }

    init(http: HTTPS, storage: any PrivateStorage, device: any DeviceSigning) {
        origin = http.origin
        self.http = http
        self.storage = storage
        self.device = device
    }

    private var bindingAccount: String { "binding:" + origin.description }
    private func keyAccount(_ service: ServiceIdentity) -> String {
        "device:\(origin.description):\(service.serverID):\(service.incarnation):\(service.authorityEpoch)"
    }

    public func close() {
        closed = true
        refreshTask?.cancel()
        access = nil
        resetProjections()
        http.close()
    }

    public func unpairedServiceIdentity() async throws -> ServiceIdentity {
        try ensureOpen()
        let reply = try await http.exchange(http.request("GET", ["v1", "service"]))
        let identity = try reply.data(ServiceIdentity.self)
        try ensureOpen()
        return identity
    }

    public func probe() async throws -> ConnectionProbe {
        let identity = try await unpairedServiceIdentity()
        if let previous = service, !sameInstallation(previous, identity) {
            fence()
            throw ClientError.identityChanged
        }
        let saved = try storage.read(bindingAccount).flatMap { try JSONDecoder().decode(OwnerBinding?.self, from: $0) }
        if let saved, saved.scope.origin != origin || !saved.scope.matches(identity) {
            fence()
            throw ClientError.identityChanged
        }
        service = identity
        if binding == nil { binding = saved }
        return ConnectionProbe(service: identity, bound: binding != nil, refreshAvailable: binding?.refresh != nil)
    }

    /// The Connection view calls this only after the owner explicitly accepts the displayed replacement.
    /// Old journals stay sealed under their original scope.
    public func acceptReplacement(confirmed: ServiceIdentity) async throws -> ConnectionProbe {
        let identity = try await unpairedServiceIdentity()
        guard sameInstallation(identity, confirmed) else { throw ClientError.identityChanged }
        fence()
        try storage.write(JSONEncoder().encode(Optional<OwnerBinding>.none), to: bindingAccount)
        binding = nil
        service = identity
        return ConnectionProbe(service: identity, bound: false, refreshAvailable: false)
    }

    public func pairingFingerprint() throws -> String {
        guard let service, binding == nil else { throw ClientError.pairingRequired }
        try ensureOpen()
        let publicKey = try device.publicKey(in: keyAccount(service))
        guard publicKey.count == 65, publicKey.first == 4 else { throw ClientError.invalidProof }
        return publicKey.sha256
    }

    public func pair(approvalID: String, code: String, confirmedServerID: String) async throws {
        guard let service, binding == nil, !authenticating, service.serverID.opaqueID == confirmedServerID.opaqueID,
              approvalID.isWireUUID, Data(base64URL: code, count: 32) != nil else { throw ClientError.invalidProof }
        authenticating = true
        defer { authenticating = false }
        let account = keyAccount(service)
        let publicKey = try device.publicKey(in: account)
        guard publicKey.count == 65, publicKey.first == 4 else { throw ClientError.invalidProof }
        var fields = ["approval_id": approvalID, "code": code, "public_key": publicKey.base64URL]
        let route = ["v1", "auth", "owner", "pair"]
        let challenge = try await post(route + ["challenge"], fields: fields).privateData(SigningChallenge.self)
        let proof = try challenge.message(
            at: origin, service: service, purpose: "owner_pair", method: "POST /v1/auth/owner/pair/finish",
            binding: .init(approval: approvalID)
        )
        let signature = try await sign(proof.data, account: account, reason: "Pair this Mac with Checklist.")
        fields["command_id"] = proof.command
        fields["challenge_id"] = challenge.challenge_id
        fields["signature"] = signature
        let result = try await post(route + ["finish"], fields: fields).privateData(OwnerCredentials.self)
        try install(result, issuer: challenge.issuer_id, generation: challenge.issuer_generation, service: service)
    }

    /// Only explicit foreground actions call this method. Stream reconnects never prompt.
    public func refresh() async throws {
        if let refreshTask { return try await refreshTask.value }
        guard !authenticating else { throw ClientError.presenceRequired }
        let task = Task { try await renew(useRefresh: true) }
        refreshTask = task
        defer { refreshTask = nil }
        try await task.value
    }

    public func reauthenticate() async throws {
        guard refreshTask == nil else { throw ClientError.presenceRequired }
        try await renew(useRefresh: false)
    }

    private func renew(useRefresh: Bool) async throws {
        try ensureOpen()
        guard !authenticating, let service, let binding, binding.scope.matches(service) else {
            throw ClientError.pairingRequired
        }
        authenticating = true
        defer { authenticating = false }
        let token = useRefresh ? binding.refresh : nil
        if useRefresh && token?.isOwnerToken("refresh") != true { throw ClientError.pairingRequired }
        let path = useRefresh ? ["v1", "auth", "token"] : ["v1", "auth", "owner", "reauth"]
        let finish = useRefresh ? "refresh" : "finish"
        var fields = useRefresh ? [:] : ["issuer_id": binding.scope.issuer]
        let challenge: SigningChallenge
        do {
            challenge = try await post(path + ["challenge"], fields: fields.isEmpty ? nil : fields, token: token)
                .privateData(SigningChallenge.self)
        } catch ClientError.refused(401, _) {
            try forgetRefresh(binding)
            throw ClientError.pairingRequired
        } catch ClientError.refused(403, _) {
            fence()
            throw ClientError.revoked
        }
        let proof = try challenge.message(
            at: origin, service: service, purpose: useRefresh ? "token_refresh" : "owner_reauth",
            method: "POST /" + (path + [finish]).joined(separator: "/"),
            binding: .init(issuer: binding.scope.issuer, generation: binding.scope.issuerGeneration)
        )
        fields["command_id"] = proof.command
        fields["challenge_id"] = challenge.challenge_id
        fields["signature"] = try await sign(proof.data, account: keyAccount(service), reason: "Unlock your Checklist connection.")
        if useRefresh {
            // Once the rotation request may leave this process, the old token might be spent.
            // Persist that fact first so a relaunch cannot replay it and fence the new family.
            try forgetRefresh(binding)
            fence()
        }
        let result: OwnerCredentials
        do {
            result = try await post(path + [finish], fields: fields, token: token).privateData(OwnerCredentials.self)
        } catch ClientError.refused(401, _) {
            throw ClientError.pairingRequired
        } catch ClientError.refused(403, _) {
            fence()
            throw ClientError.revoked
        }
        try install(result, issuer: binding.scope.issuer, generation: binding.scope.issuerGeneration, service: service)
    }

    private func forgetRefresh(_ binding: OwnerBinding) throws {
        var updated = binding
        updated.refresh = nil
        try storage.write(JSONEncoder().encode(updated), to: bindingAccount)
        self.binding = updated
    }

    private func install(_ credentials: OwnerCredentials, issuer: String, generation: String, service: ServiceIdentity) throws {
        try ensureOpen()
        guard let current = self.service, sameInstallation(current, service) else { throw ClientError.identityChanged }
        try credentials.validate(issuer: issuer, generation: generation)
        let scope = InstallationScope(
            origin: origin, serverID: service.serverID, incarnation: service.incarnation,
            authorityEpoch: service.authorityEpoch, issuer: issuer, issuerGeneration: generation
        )
        let updated = OwnerBinding(scope: scope, refresh: credentials.refresh)
        try storage.write(JSONEncoder().encode(updated), to: bindingAccount)
        binding = updated
        resetProjections()
        access = credentials.access
        accessExpiry = .now + .seconds(credentials.seconds)
    }

    private func sign(_ data: Data, account: String, reason: String) async throws -> String {
        let stamp = authorityStamp
        let signer = try await device.authorizeSigning(in: account, reason: reason)
        try checkStamp(stamp)
        return try encodedSignature(for: data, using: signer)
    }

    func encodedSignature(for data: Data, using signer: DeviceSigner) throws -> String {
        let signature = try signer(data)
        guard signature.count == 64 else { throw ClientError.invalidProof }
        return signature.base64URL
    }

    func authorizeOwnerSigning(reason: String) async throws -> DeviceSigner {
        guard let service else { throw ClientError.pairingRequired }
        return try await device.authorizeSigning(in: keyAccount(service), reason: reason)
    }

    func post(_ path: [String], fields: [String: String]? = nil, token: String? = nil) async throws -> HTTPReply {
        var request = try http.request("POST", path, token: token)
        if let fields {
            request.httpBody = try JSONEncoder().encode(fields)
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        return try await http.exchange(request, limit: 24 * 1024)
    }

    func verifyCurrentAuthority() async throws {
        _ = try await probe()
        _ = try token()
    }

    public func currentScope() throws -> InstallationScope {
        _ = try token()
        guard let scope = binding?.scope else { throw ClientError.pairingRequired }
        return scope
    }

    func token() throws -> String {
        try ensureOpen()
        guard let access, let accessExpiry, accessExpiry > .now else {
            if self.access != nil { fence() }
            throw ClientError.pairingRequired
        }
        return access
    }

    func ensureOpen() throws {
        try Task.checkCancellation()
        guard !closed else { throw ClientError.stale }
    }

    func checkStamp(_ stamp: UUID) throws {
        try ensureOpen()
        guard stamp == authorityStamp else { throw ClientError.stale }
    }

    func noteRefusal(_ status: Int, project: String?) {
        if status == 401 || (status == 403 && project == nil) {
            fence()
        } else if status == 403, let project {
            deny(project)
        }
    }

    func deny(_ project: String) {
        deniedProjects.insert(project.opaqueID)
        invalidateProjections(project: project)
        cancelTransfers(project: project)
    }

    func invalidateProjections(project: String?) {
        cache.purge(project: project)
        for (key, read) in reads where key.query.projectID.opaqueID == project.opaqueID || key.query.projectID == nil {
            read.task.cancel()
            reads[key] = nil
        }
    }

    func fence() {
        access = nil
        accessExpiry = nil
        resetProjections()
    }

    func resetProjections() {
        live = false
        cache = ProjectionCache()
        for read in reads.values { read.task.cancel() }
        reads.removeAll()
        deniedProjects.removeAll()
        authorityStamp = UUID()
        reconciliation?.waiter?.finish()
        cancelTransfers()
    }

    private func sameInstallation(_ lhs: ServiceIdentity, _ rhs: ServiceIdentity) -> Bool {
        lhs.serverID.opaqueID == rhs.serverID.opaqueID && lhs.incarnation.opaqueID == rhs.incarnation.opaqueID &&
            lhs.authorityEpoch == rhs.authorityEpoch
    }

    // These records exist only for active transfers and are removed as each call exits.
    var transfers: [UUID: ActiveTransfer] = [:]
    var commandFlights: Set<OpaqueID> = []
}
