import Darwin
import Foundation

package struct PrivateStorageStamp: Equatable, Sendable {
    package let device: UInt64, inode: UInt64; package let mtimeSeconds: Int, mtimeNanos: Int; package let size: Int64
    package static let absent = Self(device: 0, inode: 0, mtimeSeconds: 0, mtimeNanos: 0, size: 0)
}

package protocol PrivateStorage: Sendable {
    func read(_ account: String) throws -> Data?
    func update(_ account: String, _ replace: (Data?) throws -> Data?) throws
    func cacheStamp(_ account: String) -> PrivateStorageStamp?
    func readStamped(_ account: String) throws -> (data: Data?, stamp: PrivateStorageStamp?)
    func updateStamped(_ account: String, _ replace: (Data?) throws -> Data?) throws -> (stamp: PrivateStorageStamp?, epoch: UInt64)
}
extension PrivateStorage {
    package func cacheStamp(_ account: String) -> PrivateStorageStamp? { nil }
    package func readStamped(_ account: String) throws -> (data: Data?, stamp: PrivateStorageStamp?) {
        let before = cacheStamp(account), data = try read(account), after = cacheStamp(account)
        return (data, before != nil && before == after ? after : nil)
    }
    package func updateStamped(_ account: String, _ replace: (Data?) throws -> Data?) throws -> (stamp: PrivateStorageStamp?, epoch: UInt64) {
        try update(account, replace); return (nil, OwnerStoreEpoch.bump())
    }
    package func write(_ data: Data, to account: String) throws { try update(account) { _ in data } }
}

package struct PrivateFileStore: PrivateStorage {
    let root: URL
    let bundleID: String

    private struct Record: Codable {
        let bundleID: String
        let dataRoot: String
        let account: String
        let data: Data
    }

    private static let directoryName = "OwnerPrivate"
    private static let directoryFlags = O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC
    private static let readFlags = O_RDONLY | O_NONBLOCK | O_NOFOLLOW | O_CLOEXEC
    private static let fileMode: mode_t = 0o600
    private static let directoryMode: mode_t = 0o700
    private static let maxBytes = 1024 * 1024

    static func filename(_ account: String) -> String { Data(account.utf8).sha256 + ".json" }

    static func application(bundleID: String) -> Self {
        let root = URL.applicationSupportDirectory.appending(path: bundleID, directoryHint: .isDirectory)
        return .init(root: root, bundleID: bundleID)
    }
    package static func localComputerID() throws -> String {
        try application(bundleID: Bundle.main.bundleIdentifier ?? "org.checklist.app.remote-dev").stableComputerID()
    }
    func stableComputerID() throws -> String {
        let account = "local-computer-id"
        if let existing = try read(account) { return try Self.computerID(existing) }
        try update(account) { existing in
            if let existing { _ = try Self.computerID(existing); return existing }
            return Data(UUID().uuidString.lowercased().utf8)
        }
        guard let saved = try read(account) else { throw ClientError.fileStore(EIO) }
        return try Self.computerID(saved)
    }
    private static func computerID(_ bytes: Data) throws -> String {
        guard let id = String(data: bytes, encoding: .utf8), id.isWireUUID,
              id != "00000000-0000-0000-0000-000000000000" else { throw ClientError.fileStore(EINVAL) }
        return id
    }

    func lockExistingRoot() throws -> FileHandle {
        guard let folder = try openRoot(create: false) else { throw ClientError.fileStore(ENOENT) }
        let lock = FileHandle(fileDescriptor: folder, closeOnDealloc: true)
        try checked(flock(folder, LOCK_EX | LOCK_NB))
        return lock
    }

    func readPrivate(_ name: String) throws -> Data? {
        try validateName(name)
        guard let folder = try openRoot(create: false) else { return nil }
        defer { close(folder) }
        return try readFile(name, in: folder)
    }

    func writePrivate(_ data: Data, named name: String, replacing: Bool = false) throws {
        try validateName(name)
        guard let folder = try openRoot(create: true) else { throw ClientError.fileStore(ENOENT) }
        defer { close(folder) }
        try checked(flock(folder, LOCK_EX))
        if replacing { _ = try readFile(name, in: folder) }
        try save(data, as: name, in: folder, exclusive: !replacing)
        guard try readFile(name, in: folder) == data else { throw ClientError.fileStore(EIO) }
    }

    private func validateName(_ name: String) throws {
        guard !name.isEmpty, name != ".", name != "..", !name.contains("/"), !name.utf8.contains(0)
        else { throw ClientError.fileStore(EINVAL) }
    }

    package func cacheStamp(_ account: String) -> PrivateStorageStamp? {
        guard root.isFileURL else { return nil }
        let folderPath = root.appending(path: Self.directoryName, directoryHint: .isDirectory).path
        var dir = stat(); if lstat(folderPath, &dir) != 0 { return errno == ENOENT ? .absent : nil }
        guard Self.matchesMode(dir, kind: S_IFDIR, mode: Self.directoryMode) else { return nil }
        var file = stat(); if lstat(folderPath + "/" + Self.filename(account), &file) != 0 { return errno == ENOENT ? .absent : nil }
        guard Self.matchesMode(file, kind: S_IFREG, mode: Self.fileMode, singleLink: true) else { return nil }
        return Self.makeStamp(file)
    }

    private static func makeStamp(_ info: stat) -> PrivateStorageStamp {
        PrivateStorageStamp(device: UInt64(bitPattern: Int64(info.st_dev)), inode: info.st_ino,
                            mtimeSeconds: info.st_mtimespec.tv_sec, mtimeNanos: info.st_mtimespec.tv_nsec, size: info.st_size)
    }

    private static func matchesMode(_ info: stat, kind: mode_t, mode: mode_t, singleLink: Bool = false) -> Bool {
        info.st_uid == geteuid() && info.st_mode & S_IFMT == kind && info.st_mode & 0o7777 == mode && (!singleLink || info.st_nlink == 1)
    }

    private func stampInFolder(_ account: String, folder: Int32) -> PrivateStorageStamp? {
        var file = stat()
        if fstatat(folder, Self.filename(account), &file, AT_SYMLINK_NOFOLLOW) != 0 { return errno == ENOENT ? .absent : nil }
        return Self.matchesMode(file, kind: S_IFREG, mode: Self.fileMode, singleLink: true) ? Self.makeStamp(file) : nil
    }

    package func read(_ account: String) throws -> Data? { try readStamped(account).data }

    package func readStamped(_ account: String) throws -> (data: Data?, stamp: PrivateStorageStamp?) {
        let before = cacheStamp(account)
        guard let folder = try openFolder(create: false) else {
            return (nil, before == .absent && cacheStamp(account) == .absent ? .absent : nil)
        }
        defer { close(folder) }
        let (data, stamp) = try readStamped(account, in: folder)
        if data == nil { return (nil, before == .absent && cacheStamp(account) == .absent ? .absent : nil) }
        return (data, stamp)
    }

    package func update(_ account: String, _ replace: (Data?) throws -> Data?) throws { _ = try updateStamped(account, replace) }

    package func updateStamped(_ account: String, _ replace: (Data?) throws -> Data?) throws -> (stamp: PrivateStorageStamp?, epoch: UInt64) {
        guard let folder = try openFolder(create: true) else { throw ClientError.fileStore(ENOENT) }
        defer { close(folder) }
        // Hold the directory lock across read, rename, read-back, stamp sampling, and epoch bump.
        try checked(flock(folder, LOCK_EX))
        let previous = try read(account, in: folder)
        let value = try replace(previous)
        if let value {
            let record = Record(bundleID: bundleID, dataRoot: root.path, account: account, data: value)
            try save(JSONEncoder().encode(record), as: Self.filename(account), in: folder)
        } else if previous != nil {
            try checked(unlinkat(folder, Self.filename(account), 0))
            try checked(fsync(folder))
        }
        guard try read(account, in: folder) == value else { throw ClientError.fileStore(EIO) }
        return (stampInFolder(account, folder: folder), OwnerStoreEpoch.bump())
    }

    func verifyModes(_ account: String) throws {
        guard let folder = try openFolder(create: false) else { throw ClientError.fileStore(ENOENT) }
        defer { close(folder) }
        guard let file = try openRecord(account, in: folder) else { throw ClientError.fileStore(ENOENT) }
        close(file)
    }

    func verifyEmptyRoot() throws {
        guard let directory = try openRoot(create: false) else { throw ClientError.fileStore(ENOENT) }
        guard let stream = fdopendir(directory) else {
            let error = errno
            close(directory)
            throw ClientError.fileStore(error)
        }
        defer { closedir(stream) }
        // The fresh probe root contains just the two directory entries.
        errno = 0
        guard readdir(stream) != nil, readdir(stream) != nil, readdir(stream) == nil,
              errno == 0 else { throw ClientError.fileStore(ENOTEMPTY) }
    }

    private func read(_ account: String, in folder: Int32) throws -> Data? { try readStamped(account, in: folder).data }

    private func readStamped(_ account: String, in folder: Int32) throws -> (data: Data?, stamp: PrivateStorageStamp?) {
        let (data, stamp) = try readFileStamped(Self.filename(account), in: folder)
        guard let data else { return (nil, nil) }
        guard let record = try? JSONDecoder().decode(Record.self, from: data) else { throw ClientError.fileStore(EINVAL) }
        guard record.bundleID == bundleID, record.dataRoot.opaqueID == root.path.opaqueID,
              record.account.opaqueID == account.opaqueID else { throw ClientError.credentialMismatch }
        return (record.data, stamp)
    }

    private func readFile(_ name: String, in folder: Int32) throws -> Data? { try readFileStamped(name, in: folder).data }

    private func readFileStamped(_ name: String, in folder: Int32) throws -> (data: Data?, stamp: PrivateStorageStamp?) {
        guard let file = try validated(openat(folder, name, Self.readFlags), kind: S_IFREG, mode: Self.fileMode) else { return (nil, nil) }
        defer { close(file) }
        var info = stat(); guard fstat(file, &info) == 0 else { throw ClientError.fileStore(errno) }
        let data = try FileHandle(fileDescriptor: file, closeOnDealloc: false).read(upToCount: Self.maxBytes + 1) ?? Data()
        guard data.count <= Self.maxBytes else { throw ClientError.fileStore(EFBIG) }
        return (data, Self.makeStamp(info))
    }

    private func openRecord(_ account: String, in folder: Int32) throws -> Int32? {
        let file = openat(folder, Self.filename(account), Self.readFlags)
        return try validated(file, kind: S_IFREG, mode: Self.fileMode)
    }

    private func save(_ bytes: Data, as name: String, in folder: Int32, exclusive: Bool = false) throws {
        guard bytes.count <= Self.maxBytes else { throw ClientError.fileStore(EFBIG) }
        let stagingName = ".pending-" + UUID().uuidString
        let flags = O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC
        let fd = openat(folder, stagingName, flags, Self.fileMode)
        guard fd >= 0 else { throw ClientError.fileStore(errno) }
        defer {
            close(fd)
            _ = unlinkat(folder, stagingName, 0)
        }
        try checked(fchmod(fd, Self.fileMode))
        try FileHandle(fileDescriptor: fd, closeOnDealloc: false).write(contentsOf: bytes)
        try checked(fsync(fd))
        if exclusive {
            try checked(renameatx_np(folder, stagingName, folder, name, UInt32(RENAME_EXCL)))
        } else {
            try checked(renameat(folder, stagingName, folder, name))
        }
        try checked(fsync(folder))
    }

    private func openFolder(create: Bool) throws -> Int32? {
        guard let rootFD = try openRoot(create: create) else { return nil }
        defer { close(rootFD) }
        if create { try makeDirectory(Self.directoryName, in: rootFD) }
        let folder = openat(rootFD, Self.directoryName, Self.directoryFlags)
        return try validated(folder, kind: S_IFDIR, mode: Self.directoryMode)
    }

    private func openRoot(create: Bool) throws -> Int32? {
        let path = root.path
        let parts = path.split(separator: "/").map(String.init)
        guard root.isFileURL, path.hasPrefix("/"), let leaf = parts.last,
              !parts.contains(where: { $0 == "." || $0 == ".." || $0.utf8.contains(0) }) else {
            throw ClientError.fileStore(EINVAL)
        }
        var current = open("/", Self.directoryFlags)
        guard current >= 0 else { throw ClientError.fileStore(errno) }
        defer { close(current) }
        for part in parts.dropLast() {
            guard let next = try openAncestor(part, in: current, create: create) else { return nil }
            close(current)
            current = next
        }
        if create { try makeDirectory(leaf, in: current) }
        let directory = openat(current, leaf, Self.directoryFlags)
        return try validated(directory, kind: S_IFDIR, mode: Self.directoryMode)
    }

    private func openAncestor(_ name: String, in parent: Int32, create: Bool) throws -> Int32? {
        var directory = openat(parent, name, Self.directoryFlags)
        if directory < 0, errno == ENOENT, create {
            try makeDirectory(name, in: parent)
            directory = openat(parent, name, Self.directoryFlags)
        }
        if directory >= 0 { return directory }
        if errno == ENOENT, !create { return nil }
        throw ClientError.fileStore(errno)
    }

    private func makeDirectory(_ name: String, in parent: Int32) throws {
        if mkdirat(parent, name, Self.directoryMode) == 0 {
            try checked(fsync(parent))
        } else if errno != EEXIST {
            throw ClientError.fileStore(errno)
        }
    }

    private func validated(_ fd: Int32, kind: mode_t, mode: mode_t) throws -> Int32? {
        if fd < 0 {
            if errno == ENOENT { return nil }
            throw ClientError.fileStore(errno)
        }
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_uid == geteuid(), info.st_mode & S_IFMT == kind,
              info.st_mode & 0o7777 == mode, kind != S_IFREG || info.st_nlink == 1 else {
            close(fd)
            throw ClientError.fileStore(EPERM)
        }
        return fd
    }

    private func checked(_ status: Int32) throws {
        guard status == 0 else { throw ClientError.fileStore(errno) }
    }
}
