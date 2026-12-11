import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistWebBridge

/// A native owner journal stand-in: counts submissions and receipt recoveries, holds runs until released and
/// answers with a commit or an error.
private actor NativeExecutor {
    private(set) var runs = 0
    private(set) var reconciled: [String?] = []
    private(set) var recovered: [String] = []
    private var outcomes: [Result<BridgeCommit, Error>] = []
    private var recoveries: [Error] = []
    private var held: [CheckedContinuation<Void, Never>] = []
    private var holding = false

    func hold() { holding = true }

    func release() {
        holding = false
        for waiter in held { waiter.resume() }
        held.removeAll()
    }

    func answer(_ outcome: Result<BridgeCommit, Error>) { outcomes.append(outcome) }

    func failRecovery(_ error: Error) { recoveries.append(error) }

    static func receipt(_ command: BridgeWrite, _ fields: String) -> BridgeReply {
        .json(#"{"command_id":"\#(command.commandID)","proof_kind":"owner_device","result":{\#(fields)},"status":"succeeded"}"#)
    }

    func run(_ command: BridgeWrite, _ nativeID: String?) async throws -> BridgeCommit {
        runs += 1
        reconciled.append(nativeID)
        if holding { await withCheckedContinuation { held.append($0) } }
        if !outcomes.isEmpty { return try outcomes.removeFirst().get() }
        return BridgeCommit(nativeID: nativeID ?? "native-\(command.commandID)", reply: Self.receipt(command, #""n":\#(runs)"#))
    }

    func recover(_ nativeID: String, _ command: BridgeWrite) throws -> BridgeReply {
        recovered.append(nativeID)
        if !recoveries.isEmpty { throw recoveries.removeFirst() }
        return Self.receipt(command, #""recovered":"\#(nativeID)""#)
    }
}

final class BridgeCommandLedgerTests: XCTestCase {
    private let command = "20000000-0000-4000-8000-000000000002"

    private func makeBackend(_ executor: NativeExecutor) throws -> NativeWebBackend {
        let client = ChecklistClient(origin: try ServerOrigin("https://checklist.example"))
        return NativeWebBackend(client: client, submit: { try await executor.run($0, $1) },
                                recover: { try await executor.recover($0, $1) })
    }

    private func write(_ args: [String: Any] = ["task_id": "t", "body": "hello"], id: String? = nil,
                       method: String = "message_send", project: String = "proj") throws -> BridgeWrite {
        try XCTUnwrap(try BridgeRequest(message: [
            "id": "m1", "kind": "write", "method": method, "project_id": project, "args": args, "command_id": id ?? command,
        ] as [String: Any]).write)
    }

    /// The same UUID with a changed method, project or arguments.
    private func changed() throws -> [BridgeWrite] {
        [try write(method: "human_request_cancel"), try write(project: "other"), try write(["task_id": "t", "body": "changed"])]
    }

    private func assertConflicts(_ backend: NativeWebBackend, _ requests: [BridgeWrite]) async {
        for request in requests {
            do {
                _ = try await backend.write(request)
                XCTFail("a changed command with a reused UUID must conflict")
            } catch {
                XCTAssertEqual((error as? BridgeHTTPFailure)?.reply, .refusal(409, code: "IDEMPOTENCY_CONFLICT"))
            }
        }
    }

    private func uuid(_ index: Int) -> String { String(format: "30000000-0000-4000-8000-%012d", index) }

    func testConcurrentRetriesOfOneCommandJoinTheSingleNativeRun() async throws {
        let executor = NativeExecutor()
        let backend = try makeBackend(executor)
        await executor.hold()
        let request = try write()
        async let first = backend.write(request)
        for _ in 0..<200 where await executor.runs == 0 { try await Task.sleep(for: .milliseconds(5)) }
        async let second = backend.write(request)
        try await Task.sleep(for: .milliseconds(50))
        await executor.release()
        let replies = try await [first, second]
        let runs = await executor.runs
        XCTAssertEqual(runs, 1, "the native command ran exactly once")
        XCTAssertEqual(replies[0], replies[1])
        XCTAssertEqual(replies[0].status, 200)
        XCTAssertTrue(replies[0].body?.contains(command) == true)
    }

    func testRetryAfterADroppedReplyReturnsTheRecordedReceiptAndRefusesAChangedCommand() async throws {
        let executor = NativeExecutor()
        let backend = try makeBackend(executor)
        let receipt = try await backend.write(try write())
        let retried = try await backend.write(try write())
        XCTAssertEqual(retried, receipt)
        await assertConflicts(backend, try changed())
        var runs = await executor.runs
        XCTAssertEqual(runs, 1, "neither the retry nor a conflict started a second native command")
        _ = try await backend.write(try write(id: uuid(3)))
        runs = await executor.runs
        XCTAssertEqual(runs, 2, "a new command UUID is a new command")
    }

    func testAnEvictedReceiptIsRecoveredFromItsNativeCommandAndNeverResubmitted() async throws {
        let executor = NativeExecutor()
        let backend = try makeBackend(executor)
        let first = try await backend.write(try write())
        for index in 1...128 { _ = try await backend.write(try write(id: uuid(index))) }
        await assertConflicts(backend, try changed())
        var recovered = await executor.recovered
        XCTAssertEqual(recovered, [], "a conflict neither submits nor recovers")
        let retried = try await backend.write(try write())
        XCTAssertEqual(retried, NativeExecutor.receipt(try write(), #""recovered":"native-\#(command)""#))
        XCTAssertNotEqual(retried, first)
        let cached = try await backend.write(try write())
        XCTAssertEqual(cached, retried, "the recovered receipt is cached again")
        let runs = await executor.runs
        recovered = await executor.recovered
        XCTAssertEqual(runs, 129, "command A was submitted once")
        XCTAssertEqual(recovered, ["native-\(command)"])
    }

    private func evictedLedger() async throws -> (BridgeCommandLedger, NativeExecutor, BridgeWrite) {
        let ledger = BridgeCommandLedger(capacity: 1)
        let executor = NativeExecutor()
        let first = try write()
        for request in [first, try write(id: uuid(1))] {
            _ = try await ledger.run(request, submit: { try await executor.run($0, $1) }, recover: { try await executor.recover($0, $1) })
        }
        return (ledger, executor, first)
    }

    func testAFailedRecoveryKeepsTheCommittedBindingAndRecoversAgain() async throws {
        let (ledger, executor, first) = try await evictedLedger()
        await executor.failRecovery(BridgeUnavailable(nativeID: "native-\(command)"))
        do {
            _ = try await ledger.run(first, submit: { try await executor.run($0, $1) }, recover: { try await executor.recover($0, $1) })
            XCTFail("expected an ambiguous recovery failure")
        } catch {
            XCTAssertTrue(error is BridgeUnavailable)
        }
        _ = try await ledger.run(first, submit: { try await executor.run($0, $1) }, recover: { try await executor.recover($0, $1) })
        let runs = await executor.runs
        let recovered = await executor.recovered
        XCTAssertEqual(runs, 2, "recovery never resubmits")
        XCTAssertEqual(recovered, ["native-\(command)", "native-\(command)"])
        let cached = await ledger.recorded
        XCTAssertEqual(cached, 1)
    }

    func testAnAmbiguousFailureKeepsTheBindingAndReconcilesTheSameNativeCommand() async throws {
        let executor = NativeExecutor()
        let backend = try makeBackend(executor)
        await executor.answer(.failure(BridgeUnavailable(nativeID: "N1")))
        do { _ = try await backend.write(try write()); XCTFail("expected an ambiguous failure") } catch {
            XCTAssertTrue(error is BridgeUnavailable)
        }
        await assertConflicts(backend, try changed())
        await executor.answer(.failure(BridgeUnavailable()))
        do { _ = try await backend.write(try write()); XCTFail("expected a second ambiguous failure") } catch {}
        await executor.answer(.failure(BridgeHTTPFailure(status: 403, code: "CAPABILITY_FORBIDDEN")))
        do { _ = try await backend.write(try write()); XCTFail("expected a refusal") } catch {}
        await assertConflicts(backend, try changed())
        let receipt = try await backend.write(try write())
        XCTAssertEqual(receipt.status, 200)
        let reconciled = await executor.reconciled
        XCTAssertEqual(reconciled, [nil, "N1", "N1", "N1"], "every retry reconciles N1; none starts a new command")
    }

    func testADefiniteRefusalOfAFreshCommandForgetsItsUUID() async throws {
        let executor = NativeExecutor()
        let backend = try makeBackend(executor)
        await executor.answer(.failure(BridgeHTTPFailure(status: 403, code: "CAPABILITY_FORBIDDEN")))
        do { _ = try await backend.write(try write()); XCTFail("expected a refusal") } catch {
            XCTAssertEqual((error as? BridgeHTTPFailure)?.reply.status, 403)
        }
        let receipt = try await backend.write(try write(["task_id": "t", "body": "edited"]))
        XCTAssertEqual(receipt.status, 200, "nothing committed, so the UUID binds to the next command")
        let reconciled = await executor.reconciled
        XCTAssertEqual(reconciled, [nil, nil])
    }

    func testAJournalRefusalOfAKnownNativeCommandKeepsItsBinding() async throws {
        let executor = NativeExecutor()
        let backend = try makeBackend(executor)
        await executor.answer(.failure(BridgeHTTPFailure(status: 403, code: "CAPABILITY_FORBIDDEN", nativeID: "N2")))
        do { _ = try await backend.write(try write()); XCTFail("expected a refusal") } catch {}
        await assertConflicts(backend, try changed())
        _ = try await backend.write(try write())
        let reconciled = await executor.reconciled
        XCTAssertEqual(reconciled, [nil, "N2"])
    }

    func testTerminalNativeRejectionKeepsBindingAndRecoversWithoutResubmitting() async throws {
        let executor = NativeExecutor()
        let backend = try makeBackend(executor)
        let rejection = BridgeHTTPFailure(status: 409, code: "REQUEST_CHANGED", nativeID: "N3", terminal: true)
        await executor.answer(.failure(rejection))
        do { _ = try await backend.write(try write()); XCTFail("expected terminal rejection") } catch {
            XCTAssertEqual((error as? BridgeHTTPFailure)?.reply, .refusal(409, code: "REQUEST_CHANGED"))
        }
        await assertConflicts(backend, try changed())
        await executor.failRecovery(rejection)
        do { _ = try await backend.write(try write()); XCTFail("expected recovered terminal rejection") } catch {
            XCTAssertEqual((error as? BridgeHTTPFailure)?.reply, .refusal(409, code: "REQUEST_CHANGED"))
        }
        let runs = await executor.runs
        let recovered = await executor.recovered
        XCTAssertEqual(runs, 1, "terminal rejection never submits a second native command")
        XCTAssertEqual(recovered, ["N3"], "exact retry reconciles through GET recovery")
    }

    func testCanonicallyEquivalentUnicodeProjectIDsConflictAsByteExactDistinctIDs() async throws {
        let executor = NativeExecutor()
        let backend = try makeBackend(executor)
        let nfc = try write(project: "caf\u{00E9}")
        let nfd = try write(project: "cafe\u{0301}")
        XCTAssertEqual(nfc.projectID, nfd.projectID, "Swift String treats NFC and NFD as equal")
        XCTAssertNotEqual(Data(nfc.projectID.utf8), Data(nfd.projectID.utf8), "UTF-8 bytes differ")
        _ = try await backend.write(nfc)
        await assertConflicts(backend, [nfd])
        let runs = await executor.runs
        XCTAssertEqual(runs, 1)
    }

    func testRecovery401KeepsCommittedBindingForLaterRecoveryWithoutResubmitting() async throws {
        let (ledger, executor, first) = try await evictedLedger()
        await executor.failRecovery(BridgeHTTPFailure(status: 401, code: nil, nativeID: "native-\(command)"))
        do {
            _ = try await ledger.run(first, submit: { try await executor.run($0, $1) }, recover: { try await executor.recover($0, $1) })
            XCTFail("expected 401 from recovery")
        } catch {
            XCTAssertEqual((error as? BridgeHTTPFailure)?.reply.status, 401)
        }
        let reply = try await ledger.run(first, submit: { try await executor.run($0, $1) }, recover: { try await executor.recover($0, $1) })
        XCTAssertEqual(reply.status, 200)
        let runs = await executor.runs
        let recovered = await executor.recovered
        XCTAssertEqual(runs, 2, "401 during recovery never drops the committed binding or resubmits")
        XCTAssertEqual(recovered, ["native-\(command)", "native-\(command)"])
    }
}
