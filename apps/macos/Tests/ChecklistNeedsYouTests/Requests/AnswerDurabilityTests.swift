import Foundation
import XCTest
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTransport

/// A fresh loopback server has a new issuer at each launch. Share only its synthetic
/// journal across launches, using the production private file store and flushes.
private final class JournalDisk: PrivateStorage, @unchecked Sendable {
    private let credentials = MemoryVault()
    let files: PrivateFileStore
    let status = Record<String>()
    let pause = DispatchSemaphore(value: 0)

    init(_ root: URL) {
        files = PrivateFileStore(root: root, bundleID: "org.checklist.tests.drafts")
    }

    func read(_ account: String) throws -> Data? {
        if account.hasPrefix("journal:") { return try files.read("synthetic-journal") }
        return try credentials.read(account)
    }

    func update(_ account: String, _ replace: (Data?) throws -> Data?) throws {
        guard account.hasPrefix("journal:") else { return try credentials.update(account, replace) }
        switch status.values.last {
        case "wait":
            status.add("writing")
            guard pause.wait(timeout: .now() + 45) == .success else { throw ClientError.fileStore(EIO) }
        case "refuse":
            status.add("retry")
            throw ClientError.fileStore(EIO)
        default: break
        }
        try files.update("synthetic-journal", replace)
    }
}

@MainActor
final class AnswerDurabilityTests: XCTestCase {
    private func run(_ root: URL, test: (RequestDesk, JournalDisk) async throws -> Void) async throws {
        let disk = JournalDisk(root)
        let fixture = try OwnerFixture { _, _, _ in false }
        defer { fixture.server.close(); disk.pause.signal() }
        let client = fixture.server.client(storage: disk, device: fixture.device)
        _ = try await client.probe()
        fixture.device.permit()
        try await client.pair(approvalID: fixture.service.approval, code: fixture.service.code,
                              confirmedServerID: fixture.service.serverID)
        let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
        let form = try OwnerRequest(entry: entry, request: wire(requestRow(withReview: false)), review: .null)
        let desk = RequestDesk.of(client, RequestTarget(entry))
        try await desk.install(form, for: client.currentScope())
        try await test(desk, disk)
        await client.close()
    }

    func testRealDiskFailureAndFullStoreSaveLatency() async throws {
        let home = FileManager.default.homeDirectoryForCurrentUser
        let root = home.appending(path: "Library/Caches/ChecklistBuild/draft-" + UUID().uuidString)
        defer {
            if FileManager.default.fileExists(atPath: root.path) {
                try? FileManager.default.moveItem(at: root, to: home.appending(path: ".Trash/" + root.lastPathComponent))
            }
        }
        try await run(root) { desk, disk in
            let writer = NativeDraftSource()
            disk.status.add("refuse")
            _ = desk.edit("notes", .string("one"), from: writer.next(), seen: 0)
            do { try await desk.flush(); XCTFail("A failed write must stay unsaved") } catch {}
            XCTAssertEqual(desk.state, .unsaved)
            XCTAssertTrue(desk.problem?.contains("disk refused") == true)
            XCTAssertEqual(desk.projection.reason, "disk")
            _ = desk.edit("notes", .string("two"), from: writer.next(), seen: 1)
            try await desk.flush()
            XCTAssertNil(desk.problem)
            try await fill(desk.client)
            XCTAssertEqual(desk.meter?.targets.count, 32)
            let p95 = try await measure(desk, writer)
            print("DRAFT KEY TO SAVED p95 \(p95) ms, room \(desk.meter?.room ?? -1) bytes")
            XCTAssertLessThanOrEqual(p95, 250)
        }
    }

    private func fill(_ client: ChecklistClient) async throws {
        for index in 1...31 {
            let data = Data(repeating: 65, count: 12_500)
            try await client.saveDraft(data, target: .init(projectID: "p", form: "draft-\(index)"))
        }
    }

    private func measure(_ desk: RequestDesk, _ writer: NativeDraftSource) async throws -> Double {
        var times = [Double]()
        for n in 1...40 {
            let start = ProcessInfo.processInfo.systemUptime
            let receipt = desk.edit("notes", .string("value \(n)"), from: writer.next(), seen: 0)
            XCTAssertEqual(receipt.state, .held)
            try await desk.flush()
            times.append((ProcessInfo.processInfo.systemUptime - start) * 1000)
            XCTAssertEqual(desk.state, .saved)
        }
        return times.sorted()[37]
    }

    /// An external test driver terminates only this isolated XCTest process once
    /// the named barrier exists, then starts the same test with a read-only phase.
    func testProcessCheckpoint() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let path = env["CHECKLIST_DRAFT_KILL_FIXTURE"], let phase = env["CHECKLIST_DRAFT_PHASE"] else {
            throw XCTSkip("Only the isolated abrupt-exit driver sets these variables.")
        }
        let folder = URL(fileURLWithPath: path)
        try await run(folder.appending(path: "store")) { desk, disk in
            if phase == "read" {
                XCTAssertEqual(desk.draft.text["notes".opaqueID], env["CHECKLIST_DRAFT_EXPECT"])
                XCTAssertEqual(desk.state, .saved)
                return
            }
            try await writeEdits(phase, desk, disk)
            let expected = try XCTUnwrap(DraftState(rawValue: phase == "full" ? "unsaved" : phase))
            guard expected == desk.state else { return XCTFail("Incorrect durability promise") }
            let barrier = folder.appending(path: "barrier")
            try Data("\(ProcessInfo.processInfo.processIdentifier) \(desk.state.rawValue)".utf8).write(to: barrier, options: .atomic)
            try await Task.sleep(for: .seconds(40))
            XCTFail("The abrupt-exit driver did not stop the process")
        }
    }

    private func writeEdits(_ phase: String, _ desk: RequestDesk, _ disk: JournalDisk) async throws {
        let writer = NativeDraftSource()
        _ = desk.edit("notes", .string("durable"), from: writer.next(), seen: 0)
        try await desk.flush()
        if phase == "held" { disk.status.add("wait") }
        if phase == "full" { try await fill(desk.client) }
        let first = phase == "full" ? String(repeating: "A", count: 16_000) : "one"
        let receipt = desk.edit("notes", .string(first), from: writer.next(), seen: 1)
        if phase == "held" { try await waitForWrite(disk) }
        let second = phase == "full" ? first + "B" : "two"
        _ = desk.edit("notes", .string(second), from: writer.next(), seen: 1)
        if phase == "saved" { try await desk.flush() }
        if phase == "full" { XCTAssertEqual(receipt.state, .unsaved) }
    }

    private func waitForWrite(_ disk: JournalDisk) async throws {
        let deadline = ContinuousClock.now + .seconds(3)
        while disk.status.values.last != "writing" && ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(5))
        }
        XCTAssertEqual(disk.status.values.last, "writing")
    }
}
