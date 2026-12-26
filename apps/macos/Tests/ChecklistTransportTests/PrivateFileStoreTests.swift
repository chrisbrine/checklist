@testable import ChecklistTestFixtures
import Darwin
import Foundation
import XCTest
@testable import ChecklistTransport

extension TransportTests {
    func testMachineEnrollmentKeepsOneStablePrivateComputerID() throws {
        let root = try makeScratch("test-local-computer-id")
        defer { retireScratch(root) }
        let files = fixtureStore(root)
        let ids = Record<String>()
        DispatchQueue.concurrentPerform(iterations: 8) { _ in
            ids.add((try? files.stableComputerID()) ?? "failed")
        }
        let id = try fixtureStore(root).stableComputerID()
        XCTAssertTrue(id.isWireUUID)
        XCTAssertEqual(ids.values, Array(repeating: id, count: 8))
        XCTAssertEqual(try permissions(recordURL(root, "local-computer-id")), 0o600)
        let invalid = Data("not-an-id".utf8)
        try files.write(invalid, to: "local-computer-id")
        XCTAssertThrowsError(try files.stableComputerID())
        XCTAssertEqual(try files.read("local-computer-id"), invalid)
    }

    func testCutoverBackupRefusesOverlappingRootLock() throws {
        let root = try makeScratch("test-cutover-backup-lock")
        defer { retireScratch(root) }
        let files = fixtureStore(root)
        let first = try files.lockExistingRoot()
        defer { try? first.close() }
        XCTAssertThrowsError(try files.lockExistingRoot()) {
            XCTAssertEqual($0 as? ClientError, .fileStore(EWOULDBLOCK))
        }
        try first.close()
        try files.lockExistingRoot().close()
    }

    func testOwnerRecordModesAtomicReplacementReadBackAndRemoval() throws {
        let root = try makeScratch("test-owner-record")
        defer { retireScratch(root) }
        let files = fixtureStore(root)
        let store = OwnerDeviceStore(files: files)
        let installation = try fixtureInstallation()
        let key = OwnerDeviceRecord.Key(publicKey: Data([4, 5]), sealedReference: Data([6, 7]))
        let scope = InstallationScope(origin: installation.origin, serverID: installation.serverID,
                                      incarnation: installation.incarnation, authorityEpoch: installation.authorityEpoch,
                                      issuer: installation.serverID, issuerGeneration: "1")
        try store.update(installation) {
            $0.key = key
            $0.binding = OwnerBinding(scope: scope, refresh: "synthetic first")
        }
        let path = recordURL(root, installation.account)
        let previous = try FileHandle(forReadingFrom: path)
        defer { try? previous.close() }
        let previousBytes = try Data(contentsOf: path)
        try store.update(installation) { $0.binding?.refresh = "synthetic second" }

        XCTAssertEqual(try previous.readToEnd(), previousBytes)
        XCTAssertNotEqual(try Data(contentsOf: path), previousBytes)
        let readBack = try XCTUnwrap(OwnerDeviceStore(files: fixtureStore(root)).read(installation))
        XCTAssertEqual(readBack.key, key)
        XCTAssertEqual(readBack.binding?.scope, scope)
        XCTAssertEqual(readBack.binding?.refresh, "synthetic second")
        XCTAssertEqual(try permissions(path.deletingLastPathComponent()), 0o700)
        XCTAssertEqual(try permissions(path), 0o600)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: path.deletingLastPathComponent().path),
                       [path.lastPathComponent])

        try files.update(installation.account) { _ in nil }
        XCTAssertFalse(FileManager.default.fileExists(atPath: path.path))
        XCTAssertNil(try store.read(installation))
        try files.update(installation.account) { _ in nil }
        XCTAssertNil(try store.read(installation))
    }

    func testOwnerStoreCreatesMissingDataRootAndAncestorsOnlyOnSave() throws {
        let root = try makeScratch("test-owner-first-save")
        defer { retireScratch(root) }
        let missing = root.appending(path: "support/app", directoryHint: .isDirectory)
        let store = fixtureStore(missing)
        XCTAssertNil(try store.read("owner"))
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: root.path), [])
        try store.write(Data([3]), to: "owner")
        XCTAssertEqual(try fixtureStore(missing).read("owner"), Data([3]))
    }

    func testOwnerRecordRefusesWrongModesAndHardLinks() throws {
        let root = try makeScratch("test-owner-modes")
        defer { retireScratch(root) }
        let store = fixtureStore(root)
        let account = "owner-synthetic"
        let path = recordURL(root, account)
        let folder = path.deletingLastPathComponent()
        let original = Data([1, 2, 3])
        try store.write(original, to: account)

        XCTAssertEqual(chmod(folder.path, 0o750), 0)
        XCTAssertThrowsError(try store.read(account))
        XCTAssertThrowsError(try store.write(Data(), to: account))
        XCTAssertEqual(chmod(folder.path, 0o700), 0)
        XCTAssertEqual(chmod(path.path, 0o640), 0)
        XCTAssertThrowsError(try store.read(account))
        XCTAssertThrowsError(try store.write(Data(), to: account))
        XCTAssertEqual(chmod(path.path, 0o600), 0)
        try FileManager.default.linkItem(at: path, to: root.appending(path: "hard-link"))
        XCTAssertThrowsError(try store.read(account))
        XCTAssertThrowsError(try store.update(account) { _ in nil })
        XCTAssertTrue(FileManager.default.fileExists(atPath: path.path))
    }

    func testOwnerStoreRefusesLinksAtEveryPathLevel() throws {
        let root = try makeScratch("test-owner-links")
        defer { retireScratch(root) }
        let actualRoot = root.appending(path: "target", directoryHint: .isDirectory)
        let parentLink = root.appending(path: "alias", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: actualRoot, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        try FileManager.default.createSymbolicLink(at: parentLink, withDestinationURL: actualRoot)
        let account = "owner-synthetic"
        let actual = fixtureStore(actualRoot)
        for path in [parentLink, parentLink.appending(path: "child")] {
            let store = fixtureStore(path)
            XCTAssertThrowsError(try store.read(account))
            XCTAssertThrowsError(try store.write(Data(), to: account))
        }

        let privateDirectory = recordURL(actualRoot, account).deletingLastPathComponent()
        let target = root.appending(path: "untouched")
        try Data([1]).write(to: target)
        try FileManager.default.createSymbolicLink(at: privateDirectory, withDestinationURL: root)
        XCTAssertThrowsError(try actual.read(account))
        XCTAssertThrowsError(try actual.write(Data(), to: account))

        let cleanRoot = root.appending(path: "separate", directoryHint: .isDirectory)
        let clean = fixtureStore(cleanRoot)
        try clean.write(Data([2]), to: "create-folder")
        try FileManager.default.createSymbolicLink(at: recordURL(cleanRoot, account), withDestinationURL: target)
        XCTAssertThrowsError(try clean.read(account))
        XCTAssertThrowsError(try clean.write(Data(), to: account))
        XCTAssertThrowsError(try clean.update(account) { _ in nil })
        XCTAssertEqual(try Data(contentsOf: target), Data([1]))
    }

    func testOwnerRecordRefusesCopiedBundleRootAndInstallation() throws {
        let root = try makeScratch("test-owner-scope")
        defer { retireScratch(root) }
        let installation = try fixtureInstallation()
        let other = try fixtureInstallation(epoch: "2")
        let files = fixtureStore(root)
        let store = OwnerDeviceStore(files: files)
        try store.update(installation) { $0.key = .init(publicKey: Data([1]), sealedReference: Data([2])) }
        let wrongBundle = OwnerDeviceStore(files: PrivateFileStore(root: root, bundleID: "org.checklist.other"))
        assertCredentialMismatch { try wrongBundle.read(installation) }

        let source = recordURL(root, installation.account)
        try FileManager.default.copyItem(at: source, to: recordURL(root, other.account))
        assertCredentialMismatch { try store.read(other) }
        assertCredentialMismatch { try store.update(other) { $0.key = nil } }

        let wrongRoot = root.appending(path: "other-root", directoryHint: .isDirectory)
        let otherFiles = fixtureStore(wrongRoot)
        try otherFiles.write(Data(), to: "create-folder")
        try FileManager.default.copyItem(at: source, to: recordURL(wrongRoot, installation.account))
        assertCredentialMismatch { try OwnerDeviceStore(files: otherFiles).read(installation) }
    }

    private func fixtureStore(_ root: URL) -> PrivateFileStore { .init(root: root, bundleID: "org.checklist.fixture") }

    private func fixtureInstallation(epoch: String = "1") throws -> OwnerInstallation {
        let id = "10000000-0000-4000-8000-000000000001"
        let service = try JSONDecoder().decode(ServiceIdentity.self, from: Data("""
            {"server_id":"\(id)","incarnation":"\(id)","authority_epoch":"\(epoch)","version":"test","capabilities":[]}
            """.utf8))
        return OwnerInstallation(origin: try ServerOrigin("https://localhost"), service: service)
    }

    private func recordURL(_ root: URL, _ account: String) -> URL {
        root.appending(path: "OwnerPrivate").appending(path: PrivateFileStore.filename(account))
    }

    private func permissions(_ url: URL) throws -> Int {
        let attributes = try FileManager.default.attributesOfItem(atPath: url.path)
        return try XCTUnwrap(attributes[.posixPermissions] as? NSNumber).intValue
    }

    private func assertCredentialMismatch<T>(_ work: () throws -> T) {
        XCTAssertThrowsError(try work()) { XCTAssertEqual($0 as? ClientError, .credentialMismatch) }
    }
}
