@_exported import ChecklistTransportCore
import Foundation

public struct ConnectionProbe: Sendable {
    public let service: ServiceIdentity
    public let bound: Bool
    public let refreshAvailable: Bool
}

public actor ChecklistClient {
    package static let accessRenewed = Notification.Name("ChecklistOwnerAccessRenewed")
    package static let didClose = Notification.Name("ChecklistClientDidClose")
    package static let ownerCommandChanged = Notification.Name("ChecklistOwnerCommandChanged")
    public nonisolated let origin: ServerOrigin
    let http: HTTPS
    let storage: any PrivateStorage
    let device: any DeviceSigning
    private let owner: OwnerDeviceStore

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
    var savedCoverage: SavedStreamCoverage?
    var proactiveRefreshTask: Task<Void, Never>?
    var nextProactiveRefresh: ContinuousClock.Instant?

    var authenticating = false
    var refreshTask: Task<Void, Error>?
    var reconnectEpoch: UInt64 = 0
    var reconnectWaiters: [UUID: CheckedContinuation<Void, Never>] = [:]

    public init(origin: ServerOrigin) {
        let bundleID = Bundle.main.bundleIdentifier ?? "org.checklist.app.remote-dev"
        let storage = PrivateFileStore.application(bundleID: bundleID)
        let store = OwnerDeviceStore(files: storage)
        self.init(http: HTTPS(origin: origin), storage: storage, device: EnclaveDevice(storage: store), owner: store)
    }

    package init(http: HTTPS, storage: any PrivateStorage, device: any DeviceSigning) {
        self.init(http: http, storage: storage, device: device, owner: nil)
    }

    init(http: HTTPS, storage: any PrivateStorage, device: any DeviceSigning, owner: OwnerDeviceStore?) {
        origin = http.origin; self.http = http; self.storage = storage; self.device = device
        self.owner = owner ?? OwnerDeviceStore(files: storage)
    }

    func installation(_ service: ServiceIdentity) -> OwnerInstallation { .init(origin: origin, service: service) }

    public func close() {
        closed = true
        refreshTask?.cancel()
        proactiveRefreshTask?.cancel(); proactiveRefreshTask = nil; nextProactiveRefresh = nil
        resumeReconnectWaiters()
        access = nil; savedCoverage = nil
        resetProjections(); http.close()
        NotificationCenter.default.post(name: Self.didClose, object: self)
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
        do {
            let saved = try owner.binding(for: installation(identity), current: service.map(installation))
            if binding != nil, saved?.scope != binding?.scope { fence() }
            service = identity
            binding = saved
            return ConnectionProbe(service: identity, bound: binding != nil, refreshAvailable: binding?.refresh != nil)
        } catch {
            fence()
            throw error
        }
    }

    /// The Connection view calls this only after the owner explicitly accepts the displayed replacement.
    /// Old journals stay sealed under their original scope.
    public func acceptReplacement(confirmed: ServiceIdentity) async throws -> ConnectionProbe {
        let identity = try await unpairedServiceIdentity()
        guard installation(identity) == installation(confirmed) else { throw ClientError.identityChanged }
        fence()
        let selected = installation(identity)
        try owner.update(selected) { $0.binding = nil }
        try owner.pin(selected, confirmingReplacement: true)
        binding = nil
        service = identity
        return ConnectionProbe(service: identity, bound: false, refreshAvailable: false)
    }

    public func pairingFingerprint() throws -> String {
        guard let service, binding == nil else { throw ClientError.pairingRequired }
        try ensureOpen()
        let publicKey = try device.publicKey(in: installation(service))
        guard publicKey.count == 65, publicKey.first == 4 else { throw ClientError.invalidProof }
        return publicKey.sha256
    }

    public func pair(approvalID: String, code: String, confirmedServerID: String) async throws {
        guard let service, binding == nil, !authenticating, service.serverID.opaqueID == confirmedServerID.opaqueID,
              approvalID.isWireUUID, Data(base64URL: code, count: 32) != nil else { throw ClientError.invalidProof }
        authenticating = true
        defer { authenticating = false }
        let selected = installation(service)
        let publicKey = try device.publicKey(in: selected)
        guard publicKey.count == 65, publicKey.first == 4 else { throw ClientError.invalidProof }
        var fields = ["approval_id": approvalID, "code": code, "public_key": publicKey.base64URL]
        let route = ["v1", "auth", "owner", "pair"]
        let challenge = try await post(route + ["challenge"], fields: fields).privateData(SigningChallenge.self)
        let proof = try challenge.message(
            at: origin, service: service, purpose: "owner_pair", method: "POST /v1/auth/owner/pair/finish",
            binding: .init(approval: approvalID)
        )
        let signature = try await sign(proof.data, installation: selected)
        fields["command_id"] = proof.command
        fields["challenge_id"] = challenge.challenge_id
        fields["signature"] = signature
        let result = try await post(route + ["finish"], fields: fields).privateData(OwnerCredentials.self)
        try install(result, issuer: challenge.issuer_id, generation: challenge.issuer_generation, service: service)
    }

    public func refresh() async throws {
        if let refreshTask { return try await refreshTask.value }
        guard !authenticating else { throw ClientError.signingUnavailable }
        let task = Task { defer { refreshTask = nil }; try await renew(useRefresh: true) }
        refreshTask = task; try await task.value
    }
    public func reauthenticate() async throws {
        guard refreshTask == nil, !authenticating else { throw ClientError.signingUnavailable }
        try await renew(useRefresh: false)
    }
    private func renew(useRefresh: Bool) async throws {
        try ensureOpen()
        guard !authenticating, let service, let binding, binding.scope.matches(service) else { throw ClientError.pairingRequired }
        authenticating = true; defer { authenticating = false }
        let token = useRefresh ? binding.refresh : nil
        if useRefresh && token?.isOwnerToken("refresh") != true { throw ClientError.pairingRequired }
        let selected = installation(service)
        try device.checkSigning(in: selected)
        let path = useRefresh ? ["v1", "auth", "token"] : ["v1", "auth", "owner", "reauth"]
        let finish = useRefresh ? "refresh" : "finish"
        var fields = useRefresh ? [:] : ["issuer_id": binding.scope.issuer]
        let challenge = try await fetchRenewChallenge(path: path, fields: fields, token: token, useRefresh: useRefresh)
        let proof = try challenge.message(
            at: origin, service: service, purpose: useRefresh ? "token_refresh" : "owner_reauth",
            method: "POST /" + (path + [finish]).joined(separator: "/"),
            binding: .init(issuer: binding.scope.issuer, generation: binding.scope.issuerGeneration)
        )
        fields["command_id"] = proof.command; fields["challenge_id"] = challenge.challenge_id
        fields["signature"] = try await sign(proof.data, installation: selected)
        if useRefresh { self.binding = try owner.forgetRefresh(binding, installation: selected) }
        let result = try await finishRenew(path: path + [finish], fields: fields, token: token, useRefresh: useRefresh)
        try install(result, issuer: binding.scope.issuer, generation: binding.scope.issuerGeneration, service: service, resetCache: !useRefresh)
    }

    private func fetchRenewChallenge(
        path: [String], fields: [String: String], token: String?, useRefresh: Bool
    ) async throws -> SigningChallenge {
        do {
            return try await post(path + ["challenge"], fields: fields.isEmpty ? nil : fields, token: token)
                .privateData(SigningChallenge.self)
        } catch ClientError.refused(401, _) {
            if useRefresh, let service, let binding { self.binding = try owner.forgetRefresh(binding, installation: installation(service)) }
            throw ClientError.pairingRequired
        } catch ClientError.refused(403, _) { savedCoverage = nil; fence(); throw ClientError.revoked }
    }
    private func install(_ credentials: OwnerCredentials, issuer: String, generation: String, service: ServiceIdentity, resetCache: Bool = false) throws {
        try ensureOpen()
        let selected = installation(service)
        guard self.service.map(installation) == selected else { throw ClientError.identityChanged }
        try credentials.validate(issuer: issuer, generation: generation)
        let scope = InstallationScope(
            origin: origin, serverID: service.serverID, incarnation: service.incarnation,
            authorityEpoch: service.authorityEpoch, issuer: issuer, issuerGeneration: generation
        )
        let sameScope = binding?.scope == scope
        let updated = OwnerBinding(scope: scope, refresh: credentials.refresh)
        try owner.pin(selected)
        try owner.update(selected) { try $0.authenticate(updated) }
        binding = updated
        if !sameScope { savedCoverage = nil }; if !sameScope || resetCache { resetProjections() }
        nextProactiveRefresh = nil; access = credentials.access
        accessExpiry = .now + .seconds(credentials.seconds)
        if sameScope { NotificationCenter.default.post(name: Self.accessRenewed, object: self) }
    }
    private func sign(_ data: Data, installation: OwnerInstallation) async throws -> String {
        let stamp = authorityStamp
        let signer = try await device.authorizeSigning(in: installation, ownerAction: false)
        try checkStamp(stamp)
        return try encodedSignature(for: data, using: signer)
    }
    func encodedSignature(for data: Data, using signer: DeviceSigner) throws -> String {
        let signature = try signer(data)
        guard signature.count == 64 else { throw ClientError.invalidProof }
        return signature.base64URL
    }
    func authorizeOwnerSigning() async throws -> DeviceSigner {
        guard let service else { throw ClientError.pairingRequired }
        return try await device.authorizeSigning(in: installation(service), ownerAction: true)
    }
    // These records exist only for active transfers and are removed as each call exits.
    let transferQueue = TransferQueue()
    var transfers: [UUID: ActiveTransfer] = [:]
    var commandFlights: Set<OpaqueID> = [], retiredExpired: Set<OpaqueID> = []
}

extension ChecklistClient {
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
    package func currentProjectScope(_ project: String) throws -> InstallationScope {
        guard !deniedProjects.contains(project.opaqueID) else { throw ClientError.revoked }
        return try currentScope()
    }
    func token() throws -> String {
        try ensureOpen()
        guard let access, let accessExpiry, accessExpiry > .now else {
            if self.access != nil { fence() }
            throw ClientError.pairingRequired
        }
        scheduleProactiveRefreshIfNeeded()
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
            if status == 403 { savedCoverage = nil }
            fence()
        } else if status == 403, let project { deny(project) }
    }
    func deny(_ project: String) {
        deniedProjects.insert(project.opaqueID)
        invalidateProjections(project: project)
        cancelTransfers(project: project)
    }
    func invalidateProjections(project: String?) {
        cache.purge { $0.query.projectID.opaqueID == project.opaqueID || $0.query.projectID == nil }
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
}
