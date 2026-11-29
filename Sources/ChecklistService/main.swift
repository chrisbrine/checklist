import Foundation
import Security
import CryptoKit
import Darwin
import ChecklistCore
import ChecklistIPC
import ChecklistBridges
import ChecklistProviders

struct Enrollment: Codable, Sendable {
    var installation: String
    var name: String
    var provider: String
    var role: String
    var projectIDs: [String]
    var sessionID: String
    var workspace: String?
    var profileID: String?
    var tokenDigest: String
    var generation: String
    var nativeEndpoint: String?
    var nativeDevice: UInt64?
    var nativeInode: UInt64?
    var assistantGrants: [String:[String:Bool]]?
    var automatic: Bool?
    var revoked: Bool?
    // Set only by the owner's disconnect; a verified native closure sets `revoked` alone.
    var ownerRevoked: Bool?
    var identityVerification: String?
    var nativeExecutionDomain: String?
    var assistantRelay: Bool?
    var relayPolicyRevision: Int?
    var relayPolicyRevisions: [String:Int]?
    var relaySelector: String?
    var nativeSessionID: String?
    // Codex only: set at bootstrap. True when the registered process was the app host and held this thread's rollout.
    var codexAppHostProven: Bool?
    // Set only for a session's first registration in this slot store. Never upgraded on reconnect.
    var nativeRelayRegistrationStore: String?
    // Prepared manual pairing remains unusable without its committed Core receipt.
    var pairingCommandID: String?
    var pairingIntentDigest: String?
    var pairingPrincipal: String?
}

/// One native write whose host status may still arrive. Kept in memory only:
/// after a restart, a late notice stays uncorrelated rather than guessed.
struct NativeInFlight: Sendable {
    let deliveryID: String
    let messageID: String
    let peerPID: Int32
    let routeGeneration: String
    let startedAt: Date
    var writeRecorded = false
    var pendingStatus: (status: NativeProviderHostStatus, correlation: String)?
}

/// Storage failure stays observable over the existing local XPC route. This
/// listener never opens a database or starts enrollment, dispatch or cleanup.
final class StorageRecoveryServer: NSObject, NSXPCListenerDelegate {
    let state: StorageRecoveryReply
    let listener = NSXPCListener(machServiceName:ChecklistInstance.current.machServiceName)
    let lifetimeLease: StorageServiceLease?
    let clientIdentity = ClientCodeIdentity.bundledAdmission()
    init(error: Error) {
        state = StorageRecoveryReply(error:error)
        lifetimeLease = try? StorageServiceLease(root:ChecklistPaths.root)
        super.init();listener.delegate = self
    }
    func listener(_ listener: NSXPCListener, shouldAcceptNewConnection connection: NSXPCConnection) -> Bool {
        clientIdentity.accept(connection) { StorageRecoveryPeer(state: self.state) }
    }
}
final class StorageRecoveryPeer: NSObject, ChecklistRPC {
    let state: StorageRecoveryReply
    init(state: StorageRecoveryReply) {self.state = state}
    func execute(_ request: Data, withReply reply: @escaping (Data)->Void) {reply(state.response(to:request))}
}

// Invariant: after startup, mutable coordinator state is confined to queue; storage/native workers carry immutable snapshots and return mutations to queue.
final class Coordinator: NSObject, NSXPCListenerDelegate, @unchecked Sendable {
    let router: CommandRouter
    let nativeRelayPolicy: SlotNativeRelayPolicy
    private let enforcesQueueIsolation: Bool
    let listener = NSXPCListener(machServiceName: ChecklistInstance.current.machServiceName)
    // Bound request envelopes, reply serialization and afterCommand bridge
    // temporaries even when the service thread's outer pool is long-lived.
    let queue: ServiceCommandQueue
    var enrollments: [String: Enrollment] = [:] {
        didSet { publishReadEnrollments() }
    }
    private let readEnrollmentLock = NSLock()
    private var readEnrollments: [String: Enrollment] = [:]
    private var stagedReadEnrollments: [String: Enrollment] = [:]
    private var stagedEnrollmentKeys = Set<String>()
    let requestReadQueue = DispatchQueue(label:"org.checklist.request-reads",qos:.userInitiated,attributes:.concurrent,autoreleaseFrequency:.workItem)
    let changeSubscriptions = ServiceChangeSubscriptions()
    private let nativeReadWakeLock = NSLock()
    private var nativeReadWakeQueued = false
    var waiters: [UUID: () -> Void] = [:]
    var backupDeferredCalls: [UUID: () -> Void] = [:]
    var nativeListener: NativeReplyListener?
    var nativeLifecycle = NativeLifecycleMonitor()
    lazy var codexAppHostRestartEffects: CodexAppHostRestartEffects = enforcesQueueIsolation ? .live : .unavailable
    var storageWake: DispatchWorkItem?
    var storageWakePlan = StorageMaintenanceWakePlan()
    let storageQueue = DispatchQueue(label:"org.checklist.storage-maintenance",qos:.utility)
    let routinePruneQueue = DispatchQueue(label:"org.checklist.record-prune",qos:.utility,autoreleaseFrequency:.workItem)
    private var routinePruneBatch = 500 // Confined to routinePruneQueue.
    private var routineCursorAfter: Int64?
    private var routineCommandScan = CommandRouter.CommandResultPruneScan()
    let workHealthQueue = DispatchQueue(label:"org.checklist.work-health",qos:.utility,autoreleaseFrequency:.workItem)
    let commandOperationQueue = DispatchQueue(label:"org.checklist.command-operations",qos:.userInitiated,attributes:.concurrent)
    // These requests can wait for a storage writer before replying. Keep each
    // admission order while leaving the coordinator free to authenticate reads.
    let ticketCaptureQueue = DispatchQueue(label:"org.checklist.ticket-capture",qos:.userInitiated)
    let epicCreationQueue = DispatchQueue(label:"org.checklist.epic-creation",qos:.userInitiated)
    let workAuthorityOperationAdmissionQueue = DispatchQueue(label:"org.checklist.work-authority-admission",qos:.userInitiated)
    let mediaRoundLinkQueue = DispatchQueue(label:"org.checklist.media-round-link",qos:.userInitiated)
    let mediaRoundDeletionAdmissionQueue = DispatchQueue(label:"org.checklist.media-round-deletion-admission",qos:.userInitiated)
    let mediaRoundDeletionQueue = DispatchQueue(label:"org.checklist.media-round-deletions",qos:.utility,attributes:.concurrent,autoreleaseFrequency:.workItem)
    var storageRunning = false
    var storageWakePlanning = false
    var storageWakeReplan = false
    private var storageWakeNeedsHeldRecheck = false
    var attemptedDeliveries = Set<String>()
    lazy var codexRoute = CodexQueueRouteState(markerFile:enrollmentFile.deletingLastPathComponent().appendingPathComponent("codex-queue-route.json"),effects:enforcesQueueIsolation && nativeRelayPolicy.enabled ? .live : .unavailable)
    var nativeInFlight: [String: NativeInFlight] = [:]
    var workHealthWake: DispatchWorkItem?
    var workHealthFailures = 0
    var workHealthRunning = false
    var workHealthRecheck = false
    private let recordSlotTiming: Bool
    private var workHealthDiagnosticTurn = 0
    private let timingDiagnosticsLock = NSLock()
    private var timingDiagnostics = CallTimingLog.enabled
    var timingDiagnosticsEnabled: Bool {
        get {timingDiagnosticsLock.withLock {timingDiagnostics}}
        set {timingDiagnosticsLock.withLock {timingDiagnostics = newValue}}
    }
    let enrollmentFile: URL
    let expectedOwnerPath: String
    let expectedOwnerHash: Data?
    let nativeCodeIdentity = NativeCodeIdentity()
    let clientIdentity = ClientCodeIdentity.bundledAdmission()
    /// A coordinator keeps credentials beside its enrollments. A temporary test root therefore
    /// reaches neither the live credential folder nor Keychain.
    let credentials: InstallationCredentialStore
    init(router: CommandRouter, enrollmentFile: URL = ChecklistPaths.root.appendingPathComponent("connections.json"), startBackgroundWork: Bool = true, credentials: InstallationCredentialStore? = nil, instance: ChecklistInstance = .current, environment: [String:String] = ProcessInfo.processInfo.environment, serviceBusyPeriods: CommandQueueBusyPeriods? = nil) {
        self.router = router
        let logURL = startBackgroundWork ? CommandQueueBusyPeriods.logURL(slot: instance.slot) : enrollmentFile.deletingLastPathComponent().appendingPathComponent("command-queue-busy.json")
        self.queue = ServiceCommandQueue(logURL: logURL, serviceBusyPeriods: serviceBusyPeriods)
        self.nativeRelayPolicy = SlotNativeRelayPolicy(instance:instance,storeRoot:enrollmentFile.deletingLastPathComponent(),incarnation:router.storeIncarnation,environment:environment)
        self.credentials = credentials ?? .production(root: enrollmentFile.deletingLastPathComponent())
        self.enforcesQueueIsolation = startBackgroundWork
        self.recordSlotTiming = startBackgroundWork && instance.slot != nil
        self.enrollmentFile = enrollmentFile
        let gui=ChecklistPaths.serviceExecutable.deletingLastPathComponent().appendingPathComponent("ChecklistApp").resolvingSymlinksInPath()
        self.expectedOwnerPath=gui.path
        var code:SecStaticCode?
        var info:CFDictionary?
        if SecStaticCodeCreateWithPath(gui as CFURL,[],&code)==errSecSuccess,let code {
            _ = SecCodeCopySigningInformation(code,SecCSFlags(rawValue:kSecCSSigningInformation),&info)
        }
        self.expectedOwnerHash=(info as? [String:Any])?[kSecCodeInfoUnique as String] as? Data
        super.init()
        router.nativeReplyListenerStatus = relayListenerStatus(state:nativeRelayPolicy.enabled ? .notStarted : .disabled)
        // The router admits one deletion per project and dispatches preparation
        // independently of the request queue and other long commands.
        router.configureCommandOperations(on:commandOperationQueue,mediaRoundDeletionQueue:mediaRoundDeletionQueue) { [weak self] _,_ in
            guard let self else {return}
            self.queue.async { [self] in
                changed()
                if enforcesQueueIsolation {
                    dispatchNative();armStorageWake(recheckHeld:true)
                    if workHealthWake == nil && workHealthFailures < 2 {runWorkHealth()}
                }
            }
        }
        router.observeWriteAdmission { [weak self] in
            guard let self else {return}
            self.queue.async { [self] in
                changed()
                self.router.resumeCommandOperations()
                if self.router.writeAdmissionStatus["locked"] as? Bool != true {
                    let deferred = Array(backupDeferredCalls.values);backupDeferredCalls.removeAll()
                    for resume in deferred {resume()}
                }
                if enforcesQueueIsolation,self.router.writeAdmissionStatus["locked"] as? Bool != true {
                    observeNativeConversationLifecycles();dispatchNative();armStorageWake(recheckHeld:true)
                    if workHealthWake == nil && workHealthFailures < 2 {runWorkHealth()}
                }
            }
        }
        if let data = try? Data(contentsOf: enrollmentFile), let records = try? JSONDecoder().decode([String: Enrollment].self, from: data) { enrollments = records }
        // Stored enrollments are available to the read lane before accepting a peer.
        publishReadEnrollments()
        listener.delegate = self
        if startBackgroundWork {
            queue.async { [weak self] in self?.observeNativeConversationLifecycles();self?.armStorageWake(recheckHeld:true);self?.runWorkHealth() }
            scheduleRoutinePrune(after: 0.05)
        }
    }

    private func scheduleRoutinePrune(after delay: TimeInterval) {
        routinePruneQueue.asyncAfter(deadline: .now() + delay) { [weak self] in
            guard let self else { return }
            let startLoad = recordSlotTiming ? CommandQueueBusyPeriods.loadAverage() : nil
            let started = ProcessInfo.processInfo.systemUptime
            let startDate = Date()
            do {
                let turn = try router.runRoutinePruneTurn(batchLimit: &routinePruneBatch, cursorAfter: routineCursorAfter,
                                                        commandScan: &routineCommandScan)
                routineCursorAfter = turn.cursorAfter
                if recordSlotTiming || CallTimingLog.enabled || turn.counts.values.contains(where: { $0 > 0 }) {
                    recordRoutinePruneTurn(started: started, date: startDate, startLoad: startLoad, turn: turn)
                }
                scheduleRoutinePrune(after: turn.nextDelay)
            } catch {
                if recordSlotTiming {
                    recordRoutinePruneTurn(started: started, date: startDate, startLoad: startLoad, turn: nil)
                }
                fputs("Routine record pruning deferred; retained records were preserved.\n", stderr)
                scheduleRoutinePrune(after: 60)
            }
        }
    }

    private func recordRoutinePruneTurn(started: TimeInterval, date: Date, startLoad: [Double]?,
                                       turn: CommandRouter.RoutinePruneTurn?) {
        let ended = ProcessInfo.processInfo.systemUptime
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        let steps = (turn?.steps ?? []).map { step -> [String: Any] in
            ["work": step.work, "resource": step.resource, "outcome": step.outcome,
             "started_at": formatter.string(from: step.startedAt), "duration_ms": step.durationMS,
             "activities_ms": step.activitiesMS]
        }
        var details: [String: Any] = ["scope": "routine_prune", "started_at": formatter.string(from: date),
                                      "counts": turn?.counts ?? [:], "steps": steps,
                                      "start_uptime_s": started, "duration_ms": (ended - started) * 1000,
                                      "loadavg": CommandQueueBusyPeriods.loadAverage()]
        if let startLoad {
            details["start_loadavg"] = startLoad
            details["end_uptime_s"] = ended
            details["ended_at"] = formatter.string(from: Date())
            details["outcome"] = turn == nil ? "deferred" : "returned"
        }
        CallTimingLog.write(details)
    }
    /// Production mutable state belongs to queue. Synchronous fixtures disable
    /// background work and own their coordinator exclusively until they enqueue work.
    func requireCommandQueue() {
        if enforcesQueueIsolation { dispatchPrecondition(condition:.onQueue(queue.dispatchQueue)) }
    }

    /// Advisory database supervision only; never launches or polls a model.
    /// One bounded page per wake; persisted deadlines survive sleep/restart.
    /// Storage can hold a page for seconds, so it never owns request admission.
    private enum WorkHealthOutcome: Sendable {
        case deferred
        case completed(enabled: Bool,changed: Int,hasMore: Bool,yielded: Bool)
        case failed(String)

        var diagnosticName: String {
            switch self {
            case .deferred: "deferred"
            case .completed(_, _, _, let yielded): yielded ? "yielded" : "completed"
            case .failed: "failed"
            }
        }
    }
    func runWorkHealth(check: (@Sendable () throws -> [String:Any])? = nil) {
        requireCommandQueue()
        guard !workHealthRunning else {workHealthRecheck = true;return}
        workHealthWake?.cancel(); workHealthWake = nil
        guard router.writeAdmissionStatus["locked"] as? Bool != true else {return}
        workHealthRunning = true
        let recordTiming = timingDiagnosticsEnabled
        let diagnosticTurn: Int?
        if recordSlotTiming && check == nil {
            workHealthDiagnosticTurn += 1
            diagnosticTurn = workHealthDiagnosticTurn
        } else {
            diagnosticTurn = nil
        }
        workHealthQueue.async { [self] in
            let startLoad = diagnosticTurn.map { _ in CommandQueueBusyPeriods.loadAverage() }
            let startedAt = diagnosticTurn.map { _ in Date() }
            let started = ProcessInfo.processInfo.systemUptime
            let outcome: WorkHealthOutcome
            do {
                let result: [String: Any]?
                if let check { result = try router.withImmediateWriteAccess(check) }
                else { result = try router.runWorkHealthChecks() }
                if let result {
                    outcome = .completed(enabled:result["enabled"] as? Bool == true,changed:result["changed"] as? Int ?? 0,hasMore:result["has_more"] as? Bool == true,yielded:result["deferred"] as? Bool == true)
                } else {outcome = .deferred}
            } catch {outcome = .failed(error.localizedDescription)}
            let ended = ProcessInfo.processInfo.systemUptime
            if let diagnosticTurn, let startedAt, let startLoad {
                let endedAt = Date()
                let formatter = ISO8601DateFormatter()
                formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
                CallTimingLog.write([
                    "scope": "work_health_maintenance", "turn": diagnosticTurn,
                    "start_uptime_s": started, "end_uptime_s": ended, "duration_ms": (ended - started) * 1000,
                    "started_at": formatter.string(from: startedAt), "ended_at": formatter.string(from: endedAt),
                    "start_loadavg": startLoad, "loadavg": CommandQueueBusyPeriods.loadAverage(),
                    "outcome": outcome.diagnosticName
                ])
            } else if recordTiming {
                CallTimingLog.write(["scope":"work_health_maintenance","start_uptime_s":started,"duration_ms":(ended-started)*1000])
            }
            queue.async { [self] in finishWorkHealth(outcome,check:check) }
        }
    }
    private func finishWorkHealth(_ outcome: WorkHealthOutcome,check: (@Sendable () throws -> [String:Any])?) {
        requireCommandQueue()
        workHealthRunning = false
        let recheck = workHealthRecheck;workHealthRecheck = false
        func schedule(after delay: TimeInterval) {
            let work = DispatchWorkItem { [weak self] in self?.runWorkHealth(check:check) }
            workHealthWake = work
            queue.asyncAfter(deadline:.now()+delay,execute:work)
        }
        switch outcome {
        case .deferred:
            // Capture can close admission between scheduling and the worker.
            // Its existing unlock observer resumes us. Preserve an unlock that
            // arrived while this worker was still returning its deferred result.
            if recheck,router.writeAdmissionStatus["locked"] as? Bool != true,workHealthFailures < 2 {schedule(after:0.1)}
        case .completed(let enabled,let changedCount,let hasMore,let yielded):
            workHealthFailures = 0
            if changedCount > 0 {changed()}
            guard !workHealthRunning else {return}
            if enabled || yielded {schedule(after:hasMore && !yielded ? 0.1 : 30)}
            else if recheck,router.writeAdmissionStatus["locked"] as? Bool != true {schedule(after:0.1)}
        case .failed(let message):
            workHealthFailures += 1
            fputs("Work health check deferred; durable requests and claims retained: \(message)\n",stderr)
            guard workHealthFailures < 2 else { return }
            schedule(after:30)
        }
    }

    /// One-shot durable cleanup deadline. Held work waits for a relevant
    /// command or an actual lease deadline; this is not a model/pickup loop.
    func armStorageWake(loadDeadline: (@Sendable () throws -> Date?)? = nil, diagnostics: Bool = false,
                        recheckHeld: Bool = false) {
        requireCommandQueue()
        storageWakeNeedsHeldRecheck = storageWakeNeedsHeldRecheck || recheckHeld
        guard !storageRunning else {return}
        if storageWakePlanning {storageWakeReplan = true;return}
        storageWakePlanning = true
        let held = storageWakeNeedsHeldRecheck
        storageWakeNeedsHeldRecheck = false
        let recordTiming = diagnostics || timingDiagnosticsEnabled
        // Deadline discovery parses retained job metadata. It is a pure read,
        // not request admission work. One in-flight read and one dirty bit bound
        // repeated command wakes without losing a change made during that read.
        storageQueue.async { [self] in
            let started = ProcessInfo.processInfo.systemUptime
            let next: Date?
            do {
                if let loadDeadline {next = try loadDeadline()}
                else {next = try router.nextArchiveCleanupDeadline(recheckHeld:held)}
            } catch {next = Date().addingTimeInterval(60)}
            if recordTiming {CallTimingLog.write(["scope":"storage_wake_plan","start_uptime_s":started,"duration_ms":(ProcessInfo.processInfo.systemUptime-started)*1000])}
            queue.async { [self] in
                storageWakePlanning = false
                let replan = storageWakeReplan;storageWakeReplan = false
                // A previously armed timer may have fired during discovery.
                // That maintenance turn owns the next fresh scheduling read.
                guard !storageRunning else {
                    storageWakeNeedsHeldRecheck = storageWakeNeedsHeldRecheck || held
                    return
                }
                installStorageWake(next)
                if replan {armStorageWake(loadDeadline:loadDeadline,diagnostics:diagnostics)}
            }
        }
    }
    /// Apply every completed plan before a dirty follow-up, so continuous notes
    /// cannot postpone an already discovered earlier deadline.
    func installStorageWake(_ next: Date?) {
        requireCommandQueue()
        guard storageWakePlan.update(next) else {return}
        storageWake?.cancel();storageWake = nil
        guard let deadline = storageWakePlan.deadline else {return}
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return };self.storageWake = nil;self.storageWakePlan.fired()
            self.storageRunning = true
            let recordTiming = self.timingDiagnosticsEnabled
            self.storageQueue.async {
                let started = ProcessInfo.processInfo.systemUptime
                defer {if recordTiming {CallTimingLog.write(["scope":"storage_maintenance","start_uptime_s":started,"duration_ms":(ProcessInfo.processInfo.systemUptime-started)*1000])}}
                do { try self.router.runStorageMaintenance() }
                catch { fputs("Storage maintenance deferred; its durable state was retained.\n",stderr) }
                self.router.startDoneEvidenceBackupIfDue()
                self.queue.async {self.storageRunning = false;self.armStorageWake()}
            }
        }
        storageWake = work
        queue.asyncAfter(deadline:.now() + max(0.05,deadline.timeIntervalSinceNow),execute:work)
    }

    func listener(_ listener: NSXPCListener, shouldAcceptNewConnection connection: NSXPCConnection) -> Bool {
        clientIdentity.accept(connection, timedPeer: { Peer(coordinator: self, connection: connection, admission: $0) })
    }
    func saveEnrollments() throws {
        requireCommandQueue()
        let data = try JSONEncoder().encode(enrollments)
        try data.write(to: enrollmentFile, options: .atomic)
        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: enrollmentFile.path)
    }
    func beginStagingEnrollment(_ installation: String) {
        requireCommandQueue()
        precondition(stagedEnrollmentKeys.insert(installation).inserted)
    }
    func finishStagingEnrollment(_ installation: String) {
        requireCommandQueue()
        precondition(stagedEnrollmentKeys.remove(installation) != nil)
        publishReadEnrollments()
    }
    private func publishReadEnrollments() {
        var next = enrollments
        var staged: [String: Enrollment] = [:]
        // A staged replacement must keep the previous enrollment usable.
        // An independently committed revocation still fences it in Core.
        if !stagedEnrollmentKeys.isEmpty {
            let prior = enrollmentSnapshot().committed
            for key in stagedEnrollmentKeys {
                staged[key] = next[key]
                next[key] = prior[key]
            }
        }
        readEnrollmentLock.withLock {
            readEnrollments = next
            stagedReadEnrollments = staged
        }
    }
    func enrollmentSnapshot() -> (committed: [String:Enrollment], staged: [String:Enrollment]) {
        readEnrollmentLock.withLock {(readEnrollments, stagedReadEnrollments)}
    }
    func owner(_ connection: NSXPCConnection) -> Bool { owner(peerPID:connection.processIdentifier) }
    func owner(peerPID: pid_t) -> Bool {
        var buffer = [CChar](repeating: 0, count: 4096)
        guard proc_pidpath(peerPID, &buffer, UInt32(buffer.count)) > 0 else { return false }
        let path = String(decoding: buffer.prefix { $0 != 0 }.map { UInt8(bitPattern: $0) }, as: UTF8.self)
        guard URL(fileURLWithPath:path).resolvingSymlinksInPath().path == expectedOwnerPath, path.hasSuffix(ChecklistInstance.current.ownerPathSuffix) else { return false }
        var guest: SecCode?
        let attrs = [kSecGuestAttributePid as String: NSNumber(value:peerPID)] as CFDictionary
        guard SecCodeCopyGuestWithAttributes(nil, attrs, [], &guest) == errSecSuccess, let guest else { return false }
        var requirement: SecRequirement?
        guard SecRequirementCreateWithString(ChecklistInstance.current.ownerRequirement as CFString, [], &requirement) == errSecSuccess else { return false }
        guard SecCodeCheckValidity(guest, [], requirement) == errSecSuccess,let expectedOwnerHash else { return false }
        var info:CFDictionary?
        var staticGuest:SecStaticCode?
        guard SecCodeCopyStaticCode(guest,[],&staticGuest)==errSecSuccess,let staticGuest,
              SecCodeCopySigningInformation(staticGuest,SecCSFlags(rawValue:kSecCSSigningInformation),&info)==errSecSuccess,
              let hash=(info as? [String:Any])?[kSecCodeInfoUnique as String] as? Data else { return false }
        return hash == expectedOwnerHash
    }
    func caller(_ request: [String: Any], connection: NSXPCConnection, timing: ServiceCallTiming? = nil,
                observeSessionGeneration: ((String) -> Void)? = nil) throws -> Caller {
        requireCommandQueue()
        let installation = request["installation"] as? String ?? "default"
        return try verifiedCaller(request,peerPID:connection.processIdentifier,installation:installation,
            enrollment:enrollments[installation],timing:timing,observeSessionGeneration:observeSessionGeneration)
    }
    func verifiedCaller(_ request: [String: Any], peerPID: pid_t, installation: String, enrollment: Enrollment?,
                        timing: ServiceCallTiming?, readsOnly: Bool = false, observeSessionGeneration: ((String) -> Void)?) throws -> Caller {
        if request["owner_channel"] as? Bool == true {
            guard owner(peerPID:peerPID) else { throw ChecklistError("OWNER_CHANNEL_REQUIRED", "Only the signed native Checklist app can author human actions.") }
            return Caller(role: "owner", installation: "native-app", projectIDs: [], sessionID: nil, workspace: nil)
        }
        guard let enrollment, let credential = request["credential"] as? String,
              constantEqual(SHA256.hash(data: Data(credential.utf8)).map { String(format:"%02x", $0) }.joined(), enrollment.tokenDigest) else {
            if request["method"] as? String == "service_info" {
                return Caller(role: "worker", installation: installation, projectIDs: [], sessionID: nil, workspace: nil)
            }
            throw ChecklistError("SETUP_REQUIRED", "Use Checklist from a Codex or Claude thread in this project's workspace to connect automatically.")
        }
        guard enrollment.revoked != true else { throw ChecklistError("CONNECTION_REVOKED", enrollment.ownerRevoked == true ? "This connection was disconnected by the owner." : "This connection ended. Connect again from its conversation; an owner disconnect stays final.") }
        guard ProviderPluginRegistry.bundled.plugin(enrollment.provider, requiring: .pickup) != nil else {
            throw ChecklistError("ADAPTER_UNAVAILABLE", "This provider plugin is disabled, incompatible or unqualified. Existing grants and pending messages are retained for recovery.")
        }
        var callerWorkspace=enrollment.workspace
        if enrollment.automatic == true { callerWorkspace = try ServiceCallTiming.measure(timing,"route_native_identity_ms") { try verifyAutomatic(enrollment,request:request,peerPID:peerPID,readsOnly:readsOnly) } }
        else if let bound = enrollment.workspace {
            guard let supplied = request["workspace"] as? String,
                  URL(fileURLWithPath: supplied).resolvingSymlinksInPath().standardizedFileURL.path == bound else {
                throw ChecklistError("WORKSPACE_MISMATCH", "This installation is bound to a different workspace. Use its actual --workspace binding.")
            }
        }
        guard let pid = enrollment.projectIDs.first else { throw ChecklistError("CONNECTION_REPAIR_REQUIRED", "This connection has no registered project.") }
        let generation = try requireCommittedRegistration(enrollment, project: pid,
            caller: Caller(role: "owner", installation: "connection-consistency", projectIDs: []), timing:timing,readsOnly:readsOnly)
        observeSessionGeneration?(generation)
        return Caller(role: enrollment.role, installation: enrollment.installation + "/" + enrollment.generation, projectIDs: enrollment.projectIDs, sessionID: enrollment.sessionID, workspace: enrollment.assistantRelay == true ? nil:callerWorkspace, assistantGrants:enrollment.assistantGrants ?? [:],executionDomain:enrollment.nativeExecutionDomain)
    }
    func constantEqual(_ a: String, _ b: String) -> Bool {
        let x = Array(a.utf8), y = Array(b.utf8)
        guard x.count == y.count else { return false }
        return zip(x,y).reduce(UInt8(0)) { $0 | ($1.0 ^ $1.1) } == 0
    }
    enum Routed {
        case done([String: Any], runHooks: Bool = true)
        case router(method: String, params: [String: Any], caller: Caller, expectedGeneration: String? = nil)
    }
    func execute(_ request: [String: Any], connection: NSXPCConnection, timing: ServiceCallTiming? = nil) throws -> [String: Any] {
        let routed = try ServiceCallTiming.measure(timing,"bootstrap_verification_ms") { try route(request, connection: connection, timing:timing) }
        switch routed {
        case .done(let result, _): return result
        case .router(let method, let params, let caller, let expectedGeneration):
            return try ServiceCallTiming.measure(timing,"execution_ms") {
                try router.handle(method:method,params:params,caller:caller,observeOperationWriterWait:nil,
                    expectedAuthorizationGeneration:expectedGeneration)
            }
        }
    }
    /// Resolves the caller and every coordinator-owned operation on the serial queue.
    /// A routed command needs only the router, which serializes its own writes.
    func route(_ request: [String: Any], connection: NSXPCConnection, timing: ServiceCallTiming? = nil,
               currentConnectionOnly: Bool = false) throws -> Routed {
        let method = request["method"] as? String ?? ""
        if currentConnectionOnly {
            precondition(method == "connection_bootstrap")
            return try routeNativeBootstrap(request, connection: connection, currentConnectionOnly: true, timing:timing)
        }
        // Bootstrap checks an existing committed connection without the writer.
        // Its registration/repair branches acquire their own immediate admission.
        if ["connection_pair","connection_revoke"].contains(method) || (method == "project_create" && request["owner_channel"] as? Bool != true) {
            guard let result = try router.withImmediateWriteAccess({try routeAdmitted(request,connection:connection,timing:timing)}) else {
                throw CoreError("BACKUP_SERVICE_CALL_DEFERRED","Connection setup waits for the accepted backup write queue.")
            }
            return result
        }
        return try routeAdmitted(request,connection:connection,timing:timing)
    }
    private func routeNativeBootstrap(_ request: [String: Any], connection: NSXPCConnection,
                                      currentConnectionOnly: Bool = false, timing: ServiceCallTiming? = nil) throws -> Routed {
        requireCommandQueue()
        let result = try queue.activity("connection_bootstrap") {
            try bootstrap(request["params"] as? [String: Any] ?? [:], connection: connection,
                          currentConnectionOnly: currentConnectionOnly,timing:timing)
        }
        var reply = result.reply
        reply["write_admission"] = router.writeAdmissionStatus
        return .done(reply, runHooks: result.changed)
    }
    private func routeAdmitted(_ request: [String: Any], connection: NSXPCConnection, timing: ServiceCallTiming? = nil) throws -> Routed {
        requireCommandQueue()
        ServiceCallTiming.measure(timing,"route_lifecycle_ms") { observeNativeConversationLifecycles() }
        if request["method"] as? String == "connection_bootstrap" {
            return try routeNativeBootstrap(request, connection: connection, timing:timing)
        }
        let method = request["method"] as? String ?? ""
        let params = request["params"] as? [String: Any] ?? [:]
        if method == "project_create", request["owner_channel"] as? Bool != true {
            return .done(try createWorkspaceProject(params,request:request,connection:connection))
        }
        var sessionGeneration: String?
        let caller = try caller(request, connection: connection, timing:timing, observeSessionGeneration:{sessionGeneration = $0})
        if method == "connection_list" {
            return .done(try connectionList(caller))
        }
        if method == "task_handoff_prepare" { return .done(try prepareHandoff(params, caller:caller)) }
        if method == "connection_pair" {
            guard caller.role == "owner" else { throw ChecklistError("FORBIDDEN", "Pairing requires the native owner channel.") }
            guard let installation = params["installation"] as? String, installation.range(of:"^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,79}$", options:.regularExpression) != nil else { throw ChecklistError("INVALID_INPUT", "Use a short installation identifier with letters, digits, dots or dashes.") }
            let role = params["role"] as? String ?? "worker"
            guard ["worker","assistant"].contains(role), let projects = params["project_ids"] as? [String], !projects.isEmpty, Set(projects).count == projects.count else { throw ChecklistError("INVALID_INPUT", "Choose worker or assistant and one or more distinct projects.") }
            let snapshot = try router.handle(method:"snapshot", params:[:], caller:caller)
            let snapshotData = snapshot["data"] as? [String:Any] ?? snapshot
            let validProjects = Set((snapshotData["projects"] as? [[String:Any]] ?? []).compactMap { $0["id"] as? String ?? $0["project_id"] as? String })
            guard Set(projects).isSubset(of:validProjects) else { throw ChecklistError("PROJECT_NOT_FOUND", "One of the selected projects is unavailable.") }
            let workspace = (params["workspace"] as? String).flatMap { $0.isEmpty ? nil : URL(fileURLWithPath:$0).resolvingSymlinksInPath().standardizedFileURL.path }
            if role == "worker", workspace == nil { throw ChecklistError("WORKSPACE_REQUIRED", "Workers need an explicit actual workspace.") }
            let originalIntent = params
            var priorEnrollment: Enrollment?, priorCredential: String?, snapshotTaken = false
            beginStagingEnrollment(installation)
            defer {finishStagingEnrollment(installation)}
            return .done(try router.commitConnectionRegistration(intent: originalIntent, caller: caller, preparePersistence: { operation in
                priorEnrollment = enrollments[installation]
                priorCredential = try credentials.read(installation)
                snapshotTaken = true
                var random = [UInt8](repeating: 0, count: 32)
                guard SecRandomCopyBytes(kSecRandomDefault, random.count, &random) == errSecSuccess else { throw ChecklistError("RANDOM_FAILURE", "Could not generate a pairing credential.") }
                let token = Data(random).base64EncodedString()
                let suppliedSession = originalIntent["session_id"] as? String
                var enrollment = Enrollment(installation: installation, name: originalIntent["name"] as? String ?? installation, provider: originalIntent["provider"] as? String ?? ProviderPolicyDefaults.defaultReviewProvider, role: role, projectIDs: projects, sessionID: suppliedSession.flatMap { $0.isEmpty ? nil : $0 } ?? UUID().uuidString.lowercased(), workspace: workspace, profileID: originalIntent["profile_id"] as? String, tokenDigest: SHA256.hash(data: Data(token.utf8)).map { String(format: "%02x", $0) }.joined(), generation: UUID().uuidString)
                guard ProviderPluginRegistry.bundled.plugin(enrollment.provider, requiring: .pickup) != nil else { throw ChecklistError("ADAPTER_UNAVAILABLE", "This provider plugin is disabled, incompatible or unqualified.") }
                if role == "assistant" {
                    guard let profile=enrollment.profileID,!profile.isEmpty else { throw ChecklistError("PROFILE_REQUIRED","Choose a named profile for this assistant connection.") }
                    let supplied=originalIntent["assistant_grants"] as? [String:[String:Bool]] ?? [:]
                    let allowed:Set<String>=["read","create_drafts_on_request","post_notes_on_request","receive_messages","receive_notifications"]
                    guard Set(supplied.keys).isSubset(of:Set(projects)),supplied.values.allSatisfy({Set($0.keys).isSubset(of:allowed)}) else { throw ChecklistError("INVALID_GRANTS","Grants must use the selected project IDs and supported permission fields.") }
                    enrollment.assistantGrants=Dictionary(uniqueKeysWithValues:projects.map { pid in
                        let grants=supplied[pid] ?? [:]
                        return (pid,["read":true,"create_drafts_on_request":grants["create_drafts_on_request"] ?? false,"post_notes_on_request":grants["post_notes_on_request"] ?? false,"receive_messages":grants["receive_messages"] ?? true,"receive_notifications":grants["receive_notifications"] ?? false])
                    })
                }
                if let endpoint=originalIntent["native_endpoint"] as? String,!endpoint.isEmpty {
                    guard NativeProviderTransport.validatesEndpoint(provider:enrollment.provider,endpoint:endpoint) else { throw ChecklistError("UNSUPPORTED_ROUTE","Only an explicitly selected current Claude local socket is supported. Codex uses MCP pickup.") }
                    var attributes=stat()
                    guard lstat(endpoint,&attributes)==0, attributes.st_mode & S_IFMT == S_IFSOCK, attributes.st_uid==getuid(), attributes.st_mode & 0o077==0 else { throw ChecklistError("RECIPIENT_UNAVAILABLE","Select a current same-user private native Claude socket.") }
                    enrollment.nativeEndpoint=endpoint;enrollment.nativeDevice=UInt64(attributes.st_dev);enrollment.nativeInode=UInt64(attributes.st_ino)
                }
                enrollment.pairingCommandID = operation.commandID
                enrollment.pairingIntentDigest = operation.digest
                enrollment.pairingPrincipal = caller.installation + ":" + (caller.sessionID ?? caller.role)
                var registration: [String: Any] = ["project_id": projects[0], "project_ids": projects, "session_id": enrollment.sessionID, "installation": installation + "/" + enrollment.generation, "provider": enrollment.provider, "name": enrollment.name, "role": role, "workspace": workspace ?? ""]
                if let profile = enrollment.profileID { registration["profile_id"] = profile }
                if let grants = enrollment.assistantGrants { registration["assistant_grants"] = grants }
                try credentials.write(installation, token)
                enrollments[installation] = enrollment
                try saveEnrollments()
                return ConnectionRegistrationPreparation(sessionParameters: registration, installation: installation, mcpExecutable: ChecklistPaths.serviceExecutable.deletingLastPathComponent().appendingPathComponent("checklist").path)
            }, rollback: {
                guard snapshotTaken else { return }
                try ConnectionCommit.restore(enrollment: { enrollments[installation] = priorEnrollment; try saveEnrollments() }, credential: {
                    if let priorCredential { try credentials.write(installation, priorCredential) }
                    else { try credentials.removeChecked(installation) }
                })
            }))
        }
        // Ticket-scoped owner access actions use Core's revision-checked,
        // idempotent transaction. Keep the native enrollment for explicit Allow again.
        if ["connection_revoke", "connection_allow"].contains(method), params["session_id"] != nil {
            guard caller.role == "owner" else { throw ChecklistError("FORBIDDEN", "Conversation access requires the owner.") }
            return .router(method:method,params:params,caller:caller)
        }
        if method == "connection_revoke" {
            guard caller.role == "owner", let installation = params["installation"] as? String else { throw ChecklistError("FORBIDDEN", "Disconnect requires the owner.") }
            guard let commandID = params["command_id"] as? String, UUID(uuidString: commandID) != nil else { throw ChecklistError("INVALID_INPUT", "Disconnect requires a UUID command_id.") }
            if let prior=enrollments[installation],let pid=prior.projectIDs.first {
                let result=try router.handle(method:"session_list",params:["project_id":pid],caller:caller)
                let body=result["data"] as? [String:Any] ?? result
                if let session=(body["sessions"] as? [[String:Any]])?.first(where:{$0["id"] as? String == prior.sessionID}) {
                    _ = try router.handle(method:"session_update",params:["command_id":UUID().uuidString.lowercased(),"project_id":pid,"session_id":prior.sessionID,"expected_revision":session["revision"] ?? 0,"state":"revoked"],caller:caller)
                }
            }
            if var prior=enrollments[installation],prior.automatic == true { prior.revoked=true;prior.ownerRevoked=true;enrollments[installation]=prior }
            else { enrollments.removeValue(forKey:installation) }
            try saveEnrollments(); credentials.remove(installation)
            return .done(["data":["disconnected":true], "command_id":commandID])
        }
        let expectedGeneration = ["task_create","epic_create","media_round_link_task","media_round_delete"].contains(method) ? sessionGeneration : nil
        return .router(method:method,params:params,caller:caller,expectedGeneration:expectedGeneration)
    }
    func changed() {
        requireCommandQueue()
        changeSubscriptions.changed()
        for callback in Array(waiters.values) { callback() }
    }
    func observeNativeAfterRead() {
        guard enforcesQueueIsolation else {return}
        let shouldWake = nativeReadWakeLock.withLock {
            guard !nativeReadWakeQueued else {return false}
            nativeReadWakeQueued = true
            return true
        }
        guard shouldWake else {return}
        queue.async { [self] in
            observeNativeConversationLifecycles()
            nativeReadWakeLock.withLock {nativeReadWakeQueued = false}
        }
    }
    /// A worker can report deferral after the unlock notification was delivered.
    /// Register or resume using current admission in this same queue turn.
    func afterBackupWriteAdmission(_ resume: @escaping @Sendable () -> Void) {
        requireCommandQueue()
        if router.writeAdmissionStatus["locked"] as? Bool == true {
            backupDeferredCalls[UUID()] = resume
        } else {
            queue.async(execute: resume)
        }
    }
    private func relayListenerStatus(state: NativeReplyListenerStatus.State, reason: String? = nil, usesFallbackName: Bool = false) -> NativeReplyListenerStatus {
        .init(state:state,reason:reason,usesFallbackName:usesFallbackName,
              codexQueueRelayEnabled:nativeRelayPolicy.enabled && CodexQueueRelay.enabled,
              slotRelayMode:nativeRelayPolicy.slot.map { _ in nativeRelayPolicy.enabled ? "synthetic" : "off" },
              slotRelayMessage:nativeRelayPolicy.message)
    }
    func startNativeReplies(directory: String = "/tmp/cc-socks") {
        queue.sync { startNativeRepliesOnQueue(directory:URL(fileURLWithPath:directory,isDirectory:true)) }
    }
    private func startNativeRepliesOnQueue(directory: URL) {
        guard nativeRelayPolicy.enabled else {
            router.nativeReplyListenerStatus = relayListenerStatus(state:.disabled)
            return
        }
        if !FileManager.default.fileExists(atPath:directory.path) { try? FileManager.default.createDirectory(at:directory,withIntermediateDirectories:false,attributes:[.posixPermissions:0o700]) }
        do {
            let started=try NativeReplyListener.start(directory:directory.path)
            nativeListener=started
            router.nativeReplyListenerStatus = relayListenerStatus(state:.listening,usesFallbackName:!started.hasProcessIDName)
        } catch { // The Codex queue route needs no reply listener, so its startup pass still runs.
            fputs("Native reply listener unavailable: \(error.localizedDescription)\n",stderr)
            router.nativeReplyListenerStatus = relayListenerStatus(state:.failed,reason:error.localizedDescription)
        }
        // Startup owns one pending-delivery pass; ordinary pure reads no longer
        // provide incidental dispatch after a service restart.
        queue.async { [self] in autoreleasepool {recordInterruptedCodexQueueFollowups();dispatchNative()} }
        guard let listener = nativeListener else { return }
        DispatchQueue.global(qos:.utility).async { [self, listener] in
            NativeReplyLoop.run(shouldContinue: { queue.sync { self.nativeListener != nil } },
                receive: { try listener.receiveFrame(timeout: 50) },
                onFrame: { frame in queue.async { self.recordNativeReply(frame) } },
                onError: { error in fputs("Native reply rejected: \(error.localizedDescription)\n", stderr) })
        }
    }
    /// Selection only. Core rechecks the delivery's current session/grant, and
    /// delivery_record plus the existing pre-I/O check retain the durable fence.
    static func nativeEndpointAvailable(_ enrollment: Enrollment) -> Bool {
        if codexQueueRegistration(enrollment) != nil { return CodexQueueRelay.enabled }
        guard let path = enrollment.nativeEndpoint else {return false}
        var attrs = stat()
        return lstat(path,&attrs) == 0 && UInt64(attrs.st_dev) == enrollment.nativeDevice && UInt64(attrs.st_ino) == enrollment.nativeInode
    }
    /// Codex candidates enter the worker so a refused source lookup gets a receipt.
    /// The read-only source check runs there, before any queue I/O, not on this queue.
    static func codexQueueRegistration(_ enrollment: Enrollment) -> NativeLifecycleRegistration? {
        guard enrollment.provider == "codex", enrollment.automatic == true,
              enrollment.identityVerification == ProviderPluginRegistry.bundled.plugin("codex",requiring:.workSession)?.nativeHost?.identityVerification,
              let domain = enrollment.nativeExecutionDomain else { return nil }
        return NativeLifecycleRegistration(provider:"codex",sessionID:enrollment.nativeSessionID ?? enrollment.sessionID,
            executionDomain:domain,registryPath:nil)
    }
    func nativeDispatchDeliveries(endpointAvailable: (Enrollment)->Bool = Coordinator.nativeEndpointAvailable,
                                  load: ([String:Any]) -> [String:Any]?) -> [[String:Any]] {
        requireCommandQueue()
        let sessions = enrollments.values.filter {nativeRelayPolicy.allows($0) && $0.nativeEndpoint != nil && Self.codexQueueRegistration($0) == nil && $0.revoked != true && endpointAvailable($0)}.map { $0.sessionID }
        var pending: [[String:Any]] = []
        // Bound each internal request without imposing a new installation-wide
        // enrollment limit. An empty route set performs no outbox projection.
        for start in stride(from:0,to:sessions.count,by:256) {
            let selected = Array(sessions[start..<min(start+256,sessions.count)])
            pending += load(["native_session_ids":selected,"native_dispatch_candidates":true])?["deliveries"] as? [[String:Any]] ?? []
        }
        if let selection = codexQueueSelection() {
            pending += load(["native_session_ids":selection.ids,"native_dispatch_candidates":true,"created_at_min":selection.createdMin])?["deliveries"] as? [[String:Any]] ?? []
        }
        return pending
    }
    func dispatchNative() {
        requireCommandQueue()
        guard !nativeLifecycle.resumptionInFlight, !nativeLifecycle.deferredWriteScheduled else { return }
        guard nativeRelayPolicy.enabled,router.writeAdmissionStatus["locked"] as? Bool != true else {return}
        observeNativeConversationLifecycles()
        let bridge=Caller(role:"owner",installation:"native-bridge",projectIDs:[])
        let pending = nativeDispatchDeliveries { params in
            (try? router.handle(method:"delivery_pending",params:params,caller:bridge))?["data"] as? [String:Any]
        }
        var codexPass = CodexQueuePass()
        for delivery in pending {
            guard let id=delivery["id"] as? String,!attemptedDeliveries.contains(id), delivery["push_state"] as? String == "unavailable",
                  let sid=delivery["recipient_session_id"] as? String,
                  let enrollment=enrollments.values.first(where:{$0.sessionID==sid && nativeRelayPolicy.allows($0) && $0.revoked != true && Self.nativeEndpointAvailable($0)}),
                  let message=delivery["message"] as? [String:Any],let mid=message["id"] as? String,let body=message["body"] as? String else { continue }
            // Owner notes, agent ticket notes and work health requests use the relay, but a work health request never uses the Codex queue branch. It always states its own
            // restricted class (prompting) and the real author; it never claims an originating agent's permission class.
            guard let origin=NativeRelayOrigin.forDispatch(messageOrigin:message["origin"] as? String,nativeRelay:delivery["native_relay"] as? String) else { continue }
            let author = message["author_display"] as? String ?? "unknown session"
            // JSON metadata never crosses the queue as an Any-valued dictionary.
            let subjectBytes = (delivery["subject"] as? [String:Any]).flatMap { try? JSONSerialization.data(withJSONObject:$0) }
            let ticketBytes = (delivery["ticket"] as? [String:Any]).flatMap { try? JSONSerialization.data(withJSONObject:$0) }
            if let queueRegistration = Self.codexQueueRegistration(enrollment) {
                guard enrollment.nativeEndpoint == nil,codexQueueAdmit(threadID:queueRegistration.sessionID,delivery:delivery,message:message,pass:&codexPass) else { continue }
                startCodexQueueDelivery(.init(deliveryID:id,messageID:mid,enrollment:enrollment,registration:queueRegistration,origin:origin,author:author,body:body,subject:subjectBytes,ticket:ticketBytes,createdAt:message["created_at"] as? String ?? ""))
                continue
            }
            guard let endpoint = enrollment.nativeEndpoint,let listener=nativeListener else { continue }
            var attrs=stat()
            guard lstat(endpoint,&attrs)==0,UInt64(attrs.st_dev)==enrollment.nativeDevice,UInt64(attrs.st_ino)==enrollment.nativeInode else { continue }
            attemptedDeliveries.insert(id)
            // Persist an uncertainty fence BEFORE external I/O. A process crash never retries the same native write.
            do {
                guard try router.handleIfWriteAvailable(method:"delivery_record",params:["command_id":UUID().uuidString.lowercased(),"delivery_id":id,"state":"uncertain","receipt":["stage":"native_send_started","route_generation":enrollment.generation]],caller:bridge) != nil else {attemptedDeliveries.remove(id);continue}
            }
            catch { fputs("Native dispatch paused: its durable send fence could not be committed.\n",stderr);continue }
            // Offer a native reply only to the exact allowance holder and generation the service will accept;
            // other recipients of a fanned-out note get no invitation. The agent decides whether to use it.
            let replyPermitted=message["reply_allowed"] as? Bool == true && message["reply_used"] as? Bool != true
                && message["reply_recipient_session_id"] as? String == sid
                && message["reply_recipient_authorization_generation"] as? String == delivery["recipient_authorization_generation"] as? String
            let peerPID=NativeProviderTransport.endpointPID(provider:enrollment.provider,endpoint:endpoint) ?? 0
            // Registered before I/O: Claude can report a hold before this write's outcome is recorded.
            nativeInFlight[id]=NativeInFlight(deliveryID:id,messageID:mid,peerPID:peerPID,routeGeneration:enrollment.generation,startedAt:Date())
            let replyAddress = listener.address
            DispatchQueue.global(qos:.utility).async { [self] in
                let state:String;let receipt:[String:Any]
                do {
                    let authorized: () -> Bool = { [self] in syncNativeLifecycleWrite { [self] () -> Bool in
                        guard self.enrollments[enrollment.installation]?.generation == enrollment.generation,
                              let currentEnrollment = self.enrollments[enrollment.installation],
                              self.nativeRelayPolicy.allows(currentEnrollment),currentEnrollment.revoked != true,
                              let current=try? self.router.handle(method:"delivery_pending",params:["native_session_ids":[sid]],caller:bridge),let data=current["data"] as? [String:Any],let deliveries=data["deliveries"] as? [[String:Any]] else { return false }
                        return deliveries.contains { $0["id"] as? String == id }
                    } }
                    guard authorized() else { throw ChecklistError("RECIPIENT_REVOKED","Native send canceled before I/O because the route was revoked.") }
                    let content=try NativeRelayContent.render(origin:origin,messageID:mid,authorDisplayName:author,body:body,subject:subjectBytes.flatMap { (try? JSONSerialization.jsonObject(with:$0)) as? [String:Any] },ticket:ticketBytes.flatMap { (try? JSONSerialization.jsonObject(with:$0)) as? [String:Any] },permittedReply:replyPermitted ? NativeRelayReply(address:replyAddress):nil)
                    guard enrollment.automatic == true,
                          let plugin=ProviderPluginRegistry.bundled.plugin(enrollment.provider, requiring: .nativePeer),
                          enrollment.identityVerification == plugin.nativeHost?.identityVerification,
                          peerPID > 1,let domain = enrollment.nativeExecutionDomain,
                          let registration = NativeLifecycleRegistration(provider:enrollment.provider,
                            sessionID:enrollment.nativeSessionID ?? enrollment.sessionID,executionDomain:domain,
                            registryPath:plugin.nativeHost?.registryPath(processID:peerPID)) else {
                        throw ChecklistError("NATIVE_REGISTRATION_UNPROVEN","Native push requires the current verified native registration; this note remains available through Checklist pickup.")
                    }
                    let sent=try NativeProviderTransport.send(provider:enrollment.provider,content:content,messageID:mid,replyAddress:replyAddress,displayName:"Checklist",endpoint:endpoint,expectedPeerPID:peerPID,expectedRegistration:registration)
                    state="transport_written";receipt=["bytes":sent.byteCount,"socket_device":sent.socketDevice,"socket_inode":sent.socketInode,"route_generation":enrollment.generation]
                } catch {
                    state=(error as? NativeBridgeError)?.deliveryMayHaveOccurred == true ? "uncertain":"failed"
                    receipt=["reason":PublicErrorText.describe(error),"route_generation":enrollment.generation]
                }
                let receiptBytes = (try? JSONSerialization.data(withJSONObject:receipt)) ?? Data("{}".utf8)
                queue.async { [self] in
                  performNativeLifecycleWrite { [self] in
                    let receipt = (try? JSONSerialization.jsonObject(with:receiptBytes)) as? [String:Any] ?? [:]
                    nativeOutcomes().record("delivery_record",params:["delivery_id":id,"state":state,"receipt":receipt],deliveryID:id,routeGeneration:enrollment.generation)
                    if state == "failed" { nativeInFlight.removeValue(forKey:id) }
                    else if var entry=nativeInFlight[id] {
                        entry.writeRecorded=true;nativeInFlight[id]=entry
                        if let pending=entry.pendingStatus { applyHostStatus(entry,pending.status,correlation:pending.correlation) }
                    }
                    changed()
                  }
                }
            }
        }
    }
    /// Native outcome writes retry storage failures and never drop a failure silently (CL-80).
    func nativeOutcomes()->NativeOutcomeRecorder {
        let bridge=Caller(role:"owner",installation:"native-bridge",projectIDs:[])
        return NativeOutcomeRecorder(handle:{ [router] method,params in try router.handle(method:method,params:params,caller:bridge) },log:{ fputs("ChecklistService: \($0)\n",stderr) })
    }
    func recordNativeReply(_ frame:NativeReplyFrame) {
        requireCommandQueue()
        performNativeLifecycleWrite { [self] in recordNativeReplyOnQueue(frame) }
    }
    private func recordNativeReplyOnQueue(_ frame:NativeReplyFrame) {
        requireCommandQueue()
        guard let object=(try? JSONSerialization.jsonObject(with:frame.data)) as? [String:Any] else { return }
        // Kernel peer identity selects one current qualified adapter before any
        // provider frame is decoded. Disabling native I/O leaves MCP pickup intact.
        let providers=Set(enrollments.values.compactMap { enrollment -> String? in
            guard nativeRelayPolicy.allows(enrollment),enrollment.revoked != true,let endpoint=enrollment.nativeEndpoint,
                  NativeProviderTransport.endpointPID(provider:enrollment.provider,endpoint:endpoint) == frame.peerPID else { return nil }
            return enrollment.provider
        })
        guard providers.count == 1,let provider=providers.first else { return }
        if let status=NativeProviderTransport.parseHostStatus(provider:provider,object:object) { recordHostStatus(status,peerPID:frame.peerPID);return }
        guard let (mid,body)=NativeProviderTransport.parseReply(provider:provider,object:object) else { return }
        let bridge=Caller(role:"owner",installation:"native-bridge",projectIDs:[])
        let pending:[String:Any]
        do { pending=try router.handle(method:"delivery_pending",params:["include_acknowledged":true],caller:bridge) }
        catch { fputs("ChecklistService: native reply to message \(mid) was not recorded; its deliveries could not be read (\((error as? CoreError)?.code ?? "COMMAND_FAILED")).\n",stderr);return }
        guard let data=pending["data"] as? [String:Any],let deliveries=data["deliveries"] as? [[String:Any]] else { return }
        // A note can fan out to a handler, child and coordinator. Pick the recipient by kernel peer only;
        // the core then accepts the reply only from the exact allowance holder.
        let forMessage=deliveries.filter { $0["message_id"] as? String == mid }
        let routes=forMessage.compactMap { d -> (sessionID:String,endpoint:String)? in
            guard let sid=d["recipient_session_id"] as? String,let enrollment=enrollments.values.first(where:{$0.sessionID==sid && $0.provider==provider && $0.revoked != true}),let endpoint=enrollment.nativeEndpoint,NativeProviderTransport.endpointPID(provider:provider,endpoint:endpoint) == frame.peerPID else { return nil }
            return (sid,endpoint)
        }
        let sessions=Set(routes.map(\.sessionID))
        guard sessions.count == 1,let sid=sessions.first,
              let d=forMessage.first(where:{$0["recipient_session_id"] as? String == sid}),let pid=d["project_id"] as? String,
              let enrolled=enrollments.values.first(where:{$0.sessionID==sid}),let deliveryID=d["id"] as? String else {
            fputs("ChecklistService: native reply to message \(mid) matches no delivery for its kernel peer; it was not recorded.\n",stderr);return
        }
        nativeOutcomes().record("native_reply_record",params:["project_id":pid,"reply_to":mid,"recipient_session_id":sid,"body":body,"source_evidence":["native_peer_pid":frame.peerPID,"native_peer_uid":frame.peerUID,"route_generation":enrolled.generation]],deliveryID:deliveryID,routeGeneration:enrolled.generation)
        changed()
    }
    /// Claude sends `peer_message_status` to the relay's `from` socket on a new connection.
    /// Correlate it only with an in-flight write whose recipient is the kernel-reported notifier
    /// and whose message ID Claude echoed exactly. Anything else stays uncorrelated.
    func recordHostStatus(_ status:NativeProviderHostStatus,peerPID:Int32) {
        requireCommandQueue()
        performNativeLifecycleWrite { [self] in recordHostStatusOnQueue(status, peerPID: peerPID) }
    }
    private func recordHostStatusOnQueue(_ status:NativeProviderHostStatus,peerPID:Int32) {
        requireCommandQueue()
        let cutoff=Date().addingTimeInterval(-300)
        nativeInFlight=nativeInFlight.filter { $0.value.startedAt > cutoff }
        let matches=nativeInFlight.values.filter { status.refers(to:$0.messageID,recipientPID:$0.peerPID,notifierPID:peerPID) }
        guard matches.count == 1,let entry=matches.first else {
            fputs("Native host status \(status.status) matches no single in-flight delivery; left uncorrelated.\n",stderr);return
        }
        guard entry.writeRecorded else { nativeInFlight[entry.deliveryID]?.pendingStatus=(status,"orig_msg_id");return }
        applyHostStatus(entry,status,correlation:"orig_msg_id")
    }
    func applyHostStatus(_ entry:NativeInFlight,_ status:NativeProviderHostStatus,correlation:String) {
        requireCommandQueue()
        performNativeLifecycleWrite { [self] in applyHostStatusOnQueue(entry, status, correlation: correlation) }
    }
    private func applyHostStatusOnQueue(_ entry:NativeInFlight,_ status:NativeProviderHostStatus,correlation:String) {
        requireCommandQueue()
        nativeInFlight[entry.deliveryID]?.pendingStatus=nil
        var receipt:[String:Any]=["host_status":status.status,"native_peer_pid":entry.peerPID,"correlation":correlation,"route_generation":entry.routeGeneration]
        if let id=status.originalMessageID { receipt["orig_msg_id"]=id }
        if let id=status.noticeID { receipt["notice_msg_id"]=id }
        if let version=status.protocolVersion { receipt["protocol_version"]=version }
        if let reason=status.reason { receipt["host_reason"]=reason }
        nativeOutcomes().record("delivery_host_status",params:["delivery_id":entry.deliveryID,"status":status.status,"receipt":receipt],deliveryID:entry.deliveryID,routeGeneration:entry.routeGeneration)
        changed()
    }
}

// Invariant: the lock owns the non-Sendable XPC callback; send atomically takes it once, so no two execution lanes invoke or retain a mutable callback together.
private final class ServiceReply: @unchecked Sendable {
    private let lock = NSLock()
    private var callback: ((Data) -> Void)?
    init(_ callback: @escaping (Data) -> Void) { self.callback = callback }
    func send(_ bytes: Data) {
        let callback = lock.withLock { let callback = self.callback; self.callback = nil; return callback }
        callback?(bytes)
    }
}

/// The decoded Foundation envelope is immutable. The request lanes do not
/// share the connection itself; independent verification uses its peer PID.
private struct IndependentRequest: @unchecked Sendable {
    let object: [String: Any]
    let method: String
    let peerPID: pid_t
}

// Invariant: connection is initialized before publication and never assigned afterward.
final class Peer: NSObject, ChecklistRPC, @unchecked Sendable {
    let coordinator: Coordinator
    private weak var connection: NSXPCConnection?
    private let admission: ClientAdmissionTiming?
    init(coordinator: Coordinator, connection: NSXPCConnection, admission: ClientAdmissionTiming? = nil) {
        self.coordinator=coordinator;self.connection=connection;self.admission=admission
    }
    func execute(_ request: Data, withReply callback: @escaping (Data) -> Void) {
        let replyOwner = ServiceReply(callback)
        let reply: @Sendable (Data) -> Void = { replyOwner.send($0) }
        guard request.count <= 4 * 1024 * 1024 else { reply(Data("{\"error\":{\"code\":\"TOO_LARGE\",\"message\":\"Command is larger than 4 MiB.\"}}".utf8));return }
        // Drain caller-thread JSON/serialization and hook temporaries for each
        // request, including off-queue reads and deferred change replies.
        let received = ProcessInfo.processInfo.systemUptime
        let (read, work) = autoreleasepool { () -> (IndependentRequest?, String) in
            guard let object = (try? JSONSerialization.jsonObject(with:request)) as? [String:Any],
                  let method = object["method"] as? String else {return (nil, Self.commandQueueWork(""))}
            let work = Self.commandQueueWork(method)
            guard let connection, CommandReply.readMethods.contains(method) || method == "connection_bootstrap" else {return (nil, work)}
            return (IndependentRequest(object:object,method:method,peerPID:connection.processIdentifier), work)
        }
        if let read {
            coordinator.requestReadQueue.async { [self] in
                executeRead(read,rawRequest:request,received:received,reply:reply)
            }
        } else {
            coordinator.queue.async(work: work) { [self] in executeOnQueue(request,received:received,reply:reply) }
        }
    }

    private static func commandQueueWork(_ method: String) -> String {
        let valid = !method.isEmpty && method.utf8.count <= 80
            && method.utf8.allSatisfy { (97...122).contains($0) || $0 == 95 }
        return valid ? "command." + method : "command.invalid_method"
    }

    private func executeRead(_ request: IndependentRequest,rawRequest: Data,received: TimeInterval,
                             reply: @escaping @Sendable (Data) -> Void) {
        let timing = request.object["diagnostics_timing"] as? Bool == true ? ServiceCallTiming(received:received,admission:admission) : nil
        timing?.queued(since:received,phase:"worker_queue_wait_ms")
        if let timing {
            coordinator.timingDiagnosticsEnabled = true
            CallTimingLog.write(["scope":"service_admission","request_id":timing.requestID,"method":request.method,
                "received_uptime_s":received,"start_uptime_s":ProcessInfo.processInfo.systemUptime])
        }
        if request.method == "changes_wait" {
            let initialAdmission = coordinator.router.writeAdmissionStatus
            let generation = initialAdmission["generation"] as? String
            let revision = initialAdmission["revision"] as? UInt64
            coordinator.changeSubscriptions.add(on:coordinator.requestReadQueue) { [self] expired in
                do {
                    let result = try coordinator.readRequest(request.object,method:request.method,peerPID:request.peerPID,timing:timing)
                    let payload = result["data"] as? [String:Any] ?? result
                    let current = coordinator.router.writeAdmissionStatus
                    guard expired || payload["changed"] as? Bool == true
                        || (current["generation"] as? String) != generation || (current["revision"] as? UInt64) != revision else {return false}
                    reply(Self.responseBytes(result,timing:timing))
                    coordinator.observeNativeAfterRead()
                } catch {reply(Self.responseBytes(["error":Self.publicError(error)],timing:timing))}
                return true
            }
            return
        }
        var result: [String:Any]
        do {
            result = try coordinator.readRequest(request.object,method:request.method,peerPID:request.peerPID,timing:timing)
        } catch is NativeBootstrapRequiresWrite {
            coordinator.queue.async { [self] in
                coordinator.enqueueNativeConnectionRequest { [self] in
                    executeOnQueue(rawRequest,received:received,reply:reply)
                }
            }
            return
        } catch {result = ["error":Self.publicError(error)]}
        if result["write_admission"] == nil {result["write_admission"] = coordinator.router.writeAdmissionStatus}
        reply(Self.responseBytes(result,timing:timing))
        if result["error"] == nil, request.method != "connection_bootstrap",
           request.object["credential"] != nil || request.object["owner_channel"] as? Bool == true {
            coordinator.observeNativeAfterRead()
        }
        if Self.writerDependentReads.contains(request.method), result["command_outcome"] as? String != "accepted" {
            let succeeded = result["error"] == nil && result["command_outcome"] as? String != "queued"
            coordinator.queue.async { [self] in
                afterCommand(succeeded:succeeded,timed:timing,method:request.method)
            }
        }
    }

    private func executeOnQueue(_ request: Data, received: TimeInterval, reply: @escaping @Sendable (Data) -> Void) {
        coordinator.requireCommandQueue()
        let dequeued = ProcessInfo.processInfo.systemUptime
        autoreleasepool {
            let object = (try? JSONSerialization.jsonObject(with:request)) as? [String:Any]
            let method = object?["method"] as? String ?? ""
            if CommandReply.expectsMutation(method),
               coordinator.nativeLifecycle.resumptionInFlight || (coordinator.nativeLifecycle.deferredWriteScheduled && !coordinator.nativeLifecycle.executingDeferredWrite) {
                coordinator.performNativeLifecycleWrite { [self] in executeOnQueue(request, received: received, reply: reply) }
                return
            }
            coordinator.queue.activity(Self.commandQueueWork(method)) {
            let timing = object?["diagnostics_timing"] as? Bool == true ? ServiceCallTiming(received:received, admission:admission) : nil
            timing?.queued(since: received, until: dequeued)
            if let timing { coordinator.timingDiagnosticsEnabled = true;CallTimingLog.write(["scope":"service_admission","request_id":timing.requestID,"method":object?["method"] as? String ?? "","received_uptime_s":received,"start_uptime_s":ProcessInfo.processInfo.systemUptime]) }
            let routed: Coordinator.Routed
            do {
                guard let connection, let object else { throw ChecklistError("INVALID_INPUT","Invalid command envelope.") }
                routed = try ServiceCallTiming.measure(timing, "bootstrap_verification_ms") {
                    try coordinator.withDeferredNativeResumption {
                        try coordinator.route(object,connection:connection,timing:timing)
                    }
                }
            } catch let continuation as NativeBootstrapContinuation {
                let started = ProcessInfo.processInfo.systemUptime
                coordinator.startNativeBootstrapContinuation(continuation) { [self] outcome in
                    if let timing { CallTimingLog.write(["scope":"native_resumption", "request_id":timing.requestID, "elapsed_ms":(ProcessInfo.processInfo.systemUptime-started)*1000]) }
                    switch outcome {
                    case .success(let bootstrap):
                        finish(bootstrap.reply, timing: timing, runHooks: bootstrap.changed, method: method, reply: reply)
                    case .failure(let error as CoreError) where error.code == "BACKUP_SERVICE_CALL_DEFERRED":
                        coordinator.afterBackupWriteAdmission { [self] in execute(request, withReply: { reply($0) }) }
                    case .failure(let error):
                        finish(["error": Self.publicError(error)], timing: timing, runHooks: true, method: method, reply: reply)
                    }
                }
                return
            } catch let error as CoreError where error.code == "BACKUP_SERVICE_CALL_DEFERRED" {
                coordinator.afterBackupWriteAdmission { [self] in execute(request,withReply:{reply($0)}) }
                return
            } catch { finish(["error":Self.publicError(error)],timing:timing,runHooks:Self.requiresAfterCommand(object?["method"] as? String ?? ""),method:object?["method"] as? String ?? "",reply:reply);return }
            switch routed {
            case .done(let result,let runHooks): finish(result,timing:timing,runHooks:runHooks,method:object?["method"] as? String ?? "",reply:reply)
            case .router(let method,let params,let caller,let expectedGeneration):
                let worker: DispatchQueue
                switch method {
                case "task_create": worker = coordinator.ticketCaptureQueue
                case "epic_create": worker = coordinator.epicCreationQueue
                case "work_checkpoint", "work_child_accept": worker = coordinator.workAuthorityOperationAdmissionQueue
                case "media_round_link_task": worker = coordinator.mediaRoundLinkQueue
                case "media_round_delete": worker = coordinator.mediaRoundDeletionAdmissionQueue
                default:
                    guard CommandRouter.runsOutsideSerialQueue(method) || coordinator.nativeLifecycle.resumptionInFlight else {
                        let result: [String:Any]
                        do { result = try ServiceCallTiming.measure(timing,"execution_ms") { try coordinator.router.handle(method:method,params:params,caller:caller,observeOperationWriterWait:timing.map { $0.recordOperationWriterWait }) } } catch { result = ["error":Self.publicError(error)] }
                        finish(result,timing:timing,runHooks:Self.requiresAfterCommand(method),method:method,reply:reply)
                        return
                    }
                    worker = DispatchQueue.global(qos:.userInitiated)
                }
                // Retain the reply until the router has its original committed
                // receipt. A client deadline does not cancel accepted work.
                // Hooks return to the coordinator after the reply.
                let router = coordinator.router
                // Freeze the JSON command before transferring it to a pooled read worker.
                let paramsBytes: Data
                do { paramsBytes = try JSONSerialization.data(withJSONObject:params) }
                catch { finish(["error":Self.publicError(error)],timing:timing,method:method,reply:reply); return }
                let queued = ProcessInfo.processInfo.systemUptime
                worker.async { [self] in autoreleasepool {
                    timing?.queued(since:queued, phase:"worker_queue_wait_ms")
                    let result: [String:Any]
                    do {
                        let params = try JSONSerialization.jsonObject(with:paramsBytes) as? [String:Any] ?? [:]
                        result = try ServiceCallTiming.measure(timing,"execution_ms") {
                            try router.handle(method:method,params:params,caller:caller,
                                observeOperationWriterWait:timing.map { $0.recordOperationWriterWait },
                                observeStoragePhase:timing.map { $0.recordStoragePhase },
                                expectedAuthorizationGeneration:expectedGeneration)
                        }
                    } catch {
                        var refusal: [String:Any] = ["error":Self.publicError(error)]
                        if ["task_create","epic_create","media_round_link_task","media_round_delete"].contains(method) {
                            refusal["write_admission"] = router.writeAdmissionStatus
                        }
                        result = refusal
                    }
                    reply(Self.responseBytes(result,timing:timing))
                    let succeeded = result["error"] == nil && !["queued","accepted"].contains(result["command_outcome"] as? String ?? "")
                    let runHooks = Self.requiresAfterCommand(method) && result["command_outcome"] as? String != "accepted"
                    coordinator.queue.async { [self] in autoreleasepool {afterCommand(succeeded:succeeded,runHooks:runHooks,timed:timing,method:method)} }
                }}
            }
            }
        }
    }
    /// These paths do not prepare managed reads/leases or repair availability.
    /// Cleanup metadata uses pooled reads and the asynchronous accounting cache;
    /// it creates no change, native delivery or storage deadline to announce.
    /// Keep hooks on other reads that can fall back to the writer.
    static func requiresAfterCommand(_ method:String) -> Bool {
        !["service_info","tool_catalog","operation_get","command_status","task_get","session_list","project_list","project_resolve","workspace_page","task_list","triage_list","epic_list","cleanup_job_list","cleanup_job_get","attachment_missing_list","storage_missing_list"].contains(method)
    }
    private static let writerDependentReads: Set<String> = [
        "attachment_read","attachment_cleanup_preview","media_original_read",
        "media_example_read_lease","media_example_read_release","operation_get","command_status"
    ]
    /// On the serial queue.
    func finish(_ result:[String:Any],timing:ServiceCallTiming? = nil,runHooks:Bool = true,method:String = "",reply:(Data)->Void) {
        coordinator.requireCommandQueue()
        var result = result;result["write_admission"] = coordinator.router.writeAdmissionStatus
        reply(Self.responseBytes(result,timing:timing))
        afterCommand(succeeded:result["error"] == nil && !["queued","accepted"].contains(result["command_outcome"] as? String ?? ""),runHooks:runHooks && result["command_outcome"] as? String != "accepted",timed:timing,method:method)
    }
    static func responseBytes(_ result:[String:Any],timing:ServiceCallTiming?) -> Data {
        if let timing {return (try? timing.encode(result)) ?? Data("{}".utf8)}
        return (try? JSONSerialization.data(withJSONObject:result,options:[.sortedKeys])) ?? Data("{}".utf8)
    }
    func afterCommand(succeeded:Bool,runHooks:Bool = true,timed:ServiceCallTiming? = nil,method:String = "") {
        coordinator.requireCommandQueue()
        // The selected pure reads cannot create deliveries or cleanup deadlines. Their hooks used
        // to re-read/project every pending native delivery after each reply.
        // Startup, committed writes and native/storage event hooks own those wakes.
        guard runHooks else { return }
        let started = ProcessInfo.processInfo.systemUptime
        defer {if let timed {CallTimingLog.write(["scope":"service_hooks","method":method,"request_id":timed.requestID,"start_uptime_s":started,"total_ms":(ProcessInfo.processInfo.systemUptime-started)*1000])}}
        if succeeded {
            var phases: [String:Any] = ["scope":"service_hook_phases","method":method,"request_id":timed?.requestID ?? "","start_uptime_s":started]
            func phase(_ name:String,_ body:()->Void) {
                guard timed != nil else {body();return}
                let start = ProcessInfo.processInfo.systemUptime
                body()
                phases[name] = (ProcessInfo.processInfo.systemUptime-start)*1000
            }
            phase("change_waiters_ms") { coordinator.changed() }
            phase("native_dispatch_ms") { coordinator.dispatchNative() }
            phase("storage_wake_ms") {
                coordinator.armStorageWake(diagnostics:timed != nil, recheckHeld:!CommandReply.readMethods.contains(method))
            }
            phase("work_health_ms") {
                if coordinator.workHealthWake == nil && coordinator.workHealthFailures < 2 { coordinator.runWorkHealth() }
            }
            if timed != nil {CallTimingLog.write(phases)}
        } else {
            // A failed/canceled backup also releases its retention barrier. Resume
            // deferred cleanup after either outcome, without waking during capture.
            coordinator.armStorageWake()
        }
    }
    static func errorBytes(_ error:Error)->Data {
        (try? JSONSerialization.data(withJSONObject:["error":publicError(error)])) ?? Data("{}".utf8)
    }
    /// Client-visible failure. SQL and storage-engine text stay in the service log only.
    static func publicError(_ error:Error)->[String:Any] {
        if PublicErrorText.containsSQL(String(describing:error)) { fputs("ChecklistService: storage failure withheld from client: \(error)\n",stderr) }
        if let e=error as? ChecklistError { return ["code":e.code,"message":PublicErrorText.scrubbed(e.message),"details":PublicErrorText.scrubbedValue(e.details)] }
        return PublicErrorText.payload(error)
    }
}

// launchd commonly supplies a 256-descriptor soft limit. Raise only this
// process's soft limit before opening storage, without changing system settings.
do {
    if let adjustment = try ServiceDescriptorLimit.raiseForStartup() {
        fputs("ChecklistService: descriptor soft limit raised from \(adjustment.previous) to \(adjustment.current).\n",stderr)
    }
} catch {
    // Headroom is a safety margin; bounded filesystem work must also function
    // when the inherited limit cannot be raised.
    fputs("ChecklistService: descriptor soft limit retained: \(error).\n",stderr)
}

// A refusal exits before storage startup or its recovery listener.
func refuseSlotInspection(_ error: Error) -> Never {
    let message = (error as? SlotStartupInspection.Refusal)?.errorDescription ?? "Cannot verify the slot inspection receipt."
    let digest = ProcessInfo.processInfo.environment[SlotStartupInspection.environmentKey] ?? "missing"
    fputs("ChecklistService: SLOT_INSPECTION_REFUSED \(digest): \(message)\n", stderr)
    exit(78)
}

let slotInspection: SlotStartupInspection?
do {
    slotInspection = try SlotStartupInspection.load(instance: .current, environment: ProcessInfo.processInfo.environment)
} catch { refuseSlotInspection(error) }

// A bounded installer operation on the selected root; it neither bootstraps a
// native session nor starts a second service or changes the source schema.
if CommandLine.arguments.dropFirst().first == "--prepare-upgrade" {
    do { try slotInspection?.verifyBeforeOpeningStore() }
    catch { refuseSlotInspection(error) }
    do {
        let result = try StorageUpgradePreparation.prepare(root:ChecklistPaths.root)
        print(String(decoding:try JSONSerialization.data(withJSONObject:result,options:.sortedKeys),as:UTF8.self))
        exit(0)
    } catch {
        fputs("Upgrade preparation failed; the old service and store were retained: \(error.localizedDescription)\n",stderr)
        exit(1)
    }
}

do {
    try ChecklistPaths.prepare()
    // Held through process lifetime, including queued native/cleanup filesystem work.
    let storageLease: StorageServiceLease
    do { storageLease = try StorageServiceLease(root:ChecklistPaths.root) }
    catch let error as CoreError where error.code == "STORE_BUSY" { exit(0) }
    // A development source binding belongs to this installed build, never another installation.
    let infoURL = ChecklistPaths.serviceExecutable.deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("Resources/build-info.json")
    if let bytes=try? Data(contentsOf:infoURL), let info=try? JSONSerialization.jsonObject(with:bytes) as? [String:Any], let source=info["source_root"] as? String { setenv("CHECKLIST_PROJECT_ROOT",source,1) }
    let busyPeriods = CommandQueueBusyPeriods(url: CommandQueueBusyPeriods.logURL(slot: ChecklistInstance.current.slot))
    let observeMaximum: (@Sendable (ServiceHoldWatchdog.Hold) -> Void)? = if ChecklistInstance.current.slot != nil {
        { busyPeriods.recordMaximum($0) }
    } else { nil }
    let observeCompleted: (@Sendable (ServiceHoldWatchdog.Hold) -> Void)? = if ChecklistInstance.current.slot != nil {
        { busyPeriods.recordCompletedSlotHold($0) }
    } else { nil }
    ServiceHoldWatchdog.shared.observe({ busyPeriods.record($0) }, maximum: observeMaximum, completed: observeCompleted)
    let router = try CommandRouter(root: ChecklistPaths.root, serviceLease: storageLease,
                                   cliCommand: ChecklistInstance.current.cliCommand, openingCheck: slotInspection?.openingCheck)
    if ChecklistInstance.current.slot == nil, let source=ProcessInfo.processInfo.environment["CHECKLIST_PROJECT_ROOT"], FileManager.default.fileExists(atPath:source) {
        let bootstrap=Caller(role:"owner",installation:"installation-bootstrap",projectIDs:[])
        let current=try router.handle(method:"project_list",params:[:],caller:bootstrap)
        let data=current["data"] as? [String:Any] ?? current
        if (data["projects"] as? [[String:Any]] ?? []).isEmpty {
            _ = try router.handle(method:"project_create",params:["name":"Checklist","key_prefix":"CL","root_path":source,"icon":"checklist","command_id":"c5e31e8c-a9e8-4108-b3bd-14d4acff9245"],caller:bootstrap)
        }
    }
    let coordinator = Coordinator(router:router,serviceBusyPeriods:busyPeriods)
    coordinator.startNativeReplies()
    // A top-level value, so it lasts for the process lifetime.
    let nativeReplyStop = coordinator.queue.sync { coordinator.nativeListener }.map { NativeReplyStopHandler(listener:$0) }
    coordinator.listener.resume()
    signal(SIGPIPE,SIG_IGN)
    print("ChecklistService ready (local XPC)")
    withExtendedLifetime(nativeReplyStop) { RunLoop.current.run() }
} catch let refusal as StoreOpeningCheck.Refusal {
    refuseSlotInspection(refusal.cause)
} catch {
    let recovery = StorageRecoveryServer(error:error)
    fputs("ChecklistService: storage recovery required; original data retained.\n",stderr)
    recovery.listener.resume()
    withExtendedLifetime(recovery) {RunLoop.current.run()}
}
