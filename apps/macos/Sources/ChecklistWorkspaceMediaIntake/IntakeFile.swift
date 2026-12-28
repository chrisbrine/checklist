import ChecklistOwner
import Darwin
import Foundation

struct IntakeFile: Equatable, Sendable {
    struct Version: Equatable, Sendable {
        let device: UInt64
        let file: UInt64
        let size: Int64
        let modified: Date

        init(_ url: URL) throws {
            let attributes = try FileManager.default.attributesOfItem(atPath: url.path)
            guard attributes[.type] as? FileAttributeType == .typeRegular,
                  let device = attributes[.systemNumber] as? NSNumber,
                  let file = attributes[.systemFileNumber] as? NSNumber,
                  let size = attributes[.size] as? NSNumber,
                  let modified = attributes[.modificationDate] as? Date else { throw IntakeFile.changed }
            self.device = device.uint64Value
            self.file = file.uint64Value
            self.size = size.int64Value
            self.modified = modified
        }
    }

    static let changed = IntakeProblem("A selected file changed or cannot be read. Choose the files again.")
    let url: URL
    let version: Version
    let digest: String
    var lastPathComponent: String { url.lastPathComponent }

    static func inspect(_ url: URL) async throws -> Self {
        let accessed = url.startAccessingSecurityScopedResource()
        defer { if accessed { url.stopAccessingSecurityScopedResource() } }
        do {
            let version = try Version(url)
            let (size, digest) = try await UploadFile.hash(url)
            guard try Version(url) == version, size == version.size else { throw changed }
            return Self(url: url, version: version, digest: digest)
        } catch is CancellationError { throw CancellationError() }
        catch { throw changed }
    }

    /// The transport reopens its input after hashing. Give it a separate,
    /// read-only file whose bytes cannot change when the Finder original is saved.
    func snapshot() async throws -> IntakeSnapshot {
        let accessed = url.startAccessingSecurityScopedResource()
        defer { if accessed { url.stopAccessingSecurityScopedResource() } }
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("intake-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        let copy = IntakeSnapshot(url: directory.appendingPathComponent(lastPathComponent))
        do {
            guard try Version(url) == version else { throw Self.changed }
            try copyBytes(to: copy.url)
            let (size, hash) = try await UploadFile.hash(copy.url)
            guard size == version.size, digest == hash, try Version(url) == version else { throw Self.changed }
            return copy
        } catch {
            copy.discard()
            if error is CancellationError { throw error }
            throw Self.changed
        }
    }

    private func copyBytes(to destination: URL) throws {
        let source = open(url.path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK)
        guard source >= 0 else { throw Self.changed }
        let input = FileHandle(fileDescriptor: source, closeOnDealloc: true)
        defer { try? input.close() }
        var info = stat()
        guard fstat(source, &info) == 0, info.st_mode & S_IFMT == S_IFREG,
              info.st_ino == version.file, info.st_size == version.size else { throw Self.changed }
        let descriptor = open(destination.path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o400)
        guard descriptor >= 0 else { throw Self.changed }
        let output = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
        defer { try? output.close() }
        var remaining = version.size
        while let bytes = try input.read(upToCount: 256 * 1024), !bytes.isEmpty {
            try Task.checkCancellation()
            remaining -= Int64(bytes.count)
            guard remaining >= 0 else { throw Self.changed }
            try output.write(contentsOf: bytes)
        }
        guard remaining == 0 else { throw Self.changed }
    }
}

struct IntakeSnapshot: Sendable {
    let url: URL

    fileprivate init(url: URL) { self.url = url }

    func discard() {
        try? FileManager.default.removeItem(at: url.deletingLastPathComponent())
    }
}
