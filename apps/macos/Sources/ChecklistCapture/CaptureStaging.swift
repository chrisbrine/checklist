import ChecklistOwner
import ChecklistTransport
import CryptoKit
import Darwin
import Foundation

struct CaptureStaging: Sendable {
    static let byteLimit: Int64 = 500 * 1024 * 1024
    let directory: URL

    static var application: Self {
        let bundleID = Bundle.main.bundleIdentifier ?? "org.checklist.app.remote"
        return .init(directory: .applicationSupportDirectory.appending(path: bundleID, directoryHint: .isDirectory)
            .appending(path: "CaptureFiles", directoryHint: .isDirectory))
    }

    func location(_ id: UUID) -> URL {
        directory.appending(path: id.uuidString.lowercased(), directoryHint: .notDirectory)
    }

    func copy(_ source: URL) throws -> StagedTicketAttachment {
        try Self.withFile(source) { input, info in
            guard info.st_size <= Self.byteLimit else { throw CaptureInputError.invalidFile }
            return try write(name: source.lastPathComponent) { output in
                let copy = try Self.copyBytes(input, to: output, expected: info.st_size)
                guard Self.unchanged(info, try Self.info(input)) else { throw ClientError.integrity }
                return copy
            }
        }
    }

    static func withFile<T>(_ source: URL, read: (FileHandle, stat) throws -> T) throws -> T {
        guard source.isFileURL else { throw CaptureInputError.invalidFile }
        let name = source.lastPathComponent
        try Self.verifyName(name)
        let access = source.startAccessingSecurityScopedResource()
        defer { if access { source.stopAccessingSecurityScopedResource() } }
        let flags = O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC
        let input = try Self.openFile(source, flags: flags)
        defer { try? input.close() }
        let info = try Self.info(input)
        guard (info.st_mode & S_IFMT) == S_IFREG, info.st_size >= 0 else { throw CaptureInputError.invalidFile }
        return try read(input, info)
    }

    static func digest(_ file: FileHandle, info: stat) throws -> String {
        let digest = try copyBytes(file, to: nil, expected: info.st_size).1
        guard unchanged(info, try Self.info(file)) else { throw ClientError.integrity }
        return digest
    }

    func copy(_ data: Data, name: String) throws -> StagedTicketAttachment {
        try Self.verifyName(name)
        guard !data.isEmpty, data.count <= 20 * 1024 * 1024 else { throw CaptureInputError.invalidFile }
        return try write(name: name) { output in
            try output.write(contentsOf: data)
            return (Int64(data.count), data.ownerDigest)
        }
    }

    private func write(
        name: String, writer: (FileHandle) throws -> (Int64, String)
    ) throws -> StagedTicketAttachment {
        let id = UUID()
        let dir = try openDirectory()
        defer { try? dir.close() }
        let path = location(id).lastPathComponent
        let descriptor = openat(dir.fileDescriptor, path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard descriptor >= 0 else { throw ClientError.fileStore(errno) }
        let output = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
        defer { try? output.close() }
        do {
            let (size, digest) = try writer(output)
            try output.synchronize()
            guard fsync(dir.fileDescriptor) == 0 else { throw ClientError.fileStore(errno) }
            return StagedTicketAttachment(id: id, name: name, bytes: size, digest: digest)
        } catch {
            _ = unlinkat(dir.fileDescriptor, path, 0)
            throw error
        }
    }

    func discard(_ id: UUID) {
        guard let dir = try? openDirectory(create: false) else { return }
        defer { try? dir.close() }
        _ = unlinkat(dir.fileDescriptor, location(id).lastPathComponent, 0)
    }

    private func openDirectory(create: Bool = true) throws -> FileHandle {
        if create {
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                     attributes: [.posixPermissions: 0o700])
        }
        let dir = try Self.openFile(directory, flags: O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        let metadata = try Self.info(dir)
        guard metadata.st_uid == geteuid(), metadata.st_mode & 0o777 == 0o700 else {
            try? dir.close()
            throw ClientError.fileStore(EACCES)
        }
        return dir
    }

    private static func openFile(_ url: URL, flags: Int32) throws -> FileHandle {
        let descriptor = open(url.path, flags)
        guard descriptor >= 0 else { throw ClientError.fileStore(errno) }
        return .init(fileDescriptor: descriptor, closeOnDealloc: true)
    }

    private static func info(_ file: FileHandle) throws -> stat {
        var result = stat()
        guard fstat(file.fileDescriptor, &result) == 0 else { throw ClientError.fileStore(errno) }
        return result
    }

    private static func unchanged(_ original: stat, _ current: stat) -> Bool {
        original.st_size == current.st_size &&
            original.st_mtimespec.tv_sec == current.st_mtimespec.tv_sec &&
            original.st_mtimespec.tv_nsec == current.st_mtimespec.tv_nsec &&
            original.st_ctimespec.tv_sec == current.st_ctimespec.tv_sec &&
            original.st_ctimespec.tv_nsec == current.st_ctimespec.tv_nsec
    }

    private static func copyBytes(_ input: FileHandle, to output: FileHandle?, expected: Int64) throws -> (Int64, String) {
        var hash = SHA256()
        var bytes: Int64 = 0
        while let data = try input.read(upToCount: 256 * 1024), !data.isEmpty {
            try Task.checkCancellation()
            bytes += Int64(data.count)
            guard bytes <= expected else { throw ClientError.integrity }
            hash.update(data: data)
            try output?.write(contentsOf: data)
        }
        guard bytes == expected else { throw ClientError.integrity }
        return (bytes, hash.finalize().map { String(format: "%02x", $0) }.joined())
    }

    private static func verifyName(_ name: String) throws {
        guard (1...255).contains(name.utf8.count), name != ".", name != "..",
              name.utf8.allSatisfy({ $0 >= 32 && $0 != 127 && $0 != 47 && $0 != 92 })
        else { throw CaptureInputError.invalidFile }
    }
}
