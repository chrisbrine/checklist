import ChecklistTransport
import Darwin
import Foundation
import os

/// Signed WebApp manifest parser and process-wide off-MainActor verified bundle cache.
package struct WebBundleAsset: Sendable {
    package static let byteLimit = 32 * 1024 * 1024
    package let mediaType: String
    package let bytes: Int
    package let sha256: String

    private static let required: Set<String> = [
        "index.html", "style.css", "manifest.webmanifest", "checklist_web_core.js", "checklist_web_core_bg.wasm", "main.js",
    ]
    private static let letters = Set("0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz".utf8)
    private static let marks = Set("._-".utf8)

    package static func inventory(at root: URL) -> [String: Self]? {
        guard let raw = read("asset-manifest.json", at: root, limit: 256 * 1024) else { return nil }
        return inventory(from: raw)
    }

    package static func inventory(from raw: Data) -> [String: Self]? {
        guard let files = entries(raw) else { return nil }
        var inventory: [String: Self] = [:], rows: [String] = [], previous = ""
        for file in files {
            guard let name = file["path"] as? String, previous < name, let asset = Self(file, name: name) else { return nil }
            inventory[name] = asset
            rows.append(asset.releaseRow(name))
            previous = name
        }
        let release = #"{"schema_version":1,"files":[\#(rows.joined(separator: ","))]}"# + "\n"
        guard raw.elementsEqual(release.utf8) || (try? CanonicalJSON.encode(raw)) != nil else { return nil }
        return required.isSubset(of: inventory.keys) ? inventory : nil
    }

    private func releaseRow(_ name: String) -> String {
        #"{"path":"\#(name)","media_type":"\#(mediaType)","bytes":\#(bytes),"sha256":"\#(sha256)"}"#
    }

    private static func entries(_ raw: Data) -> [[String: Any]]? {
        guard let document = try? JSONSerialization.jsonObject(with: raw) as? [String: Any],
              document.count == 2, integer(document["schema_version"]) == 1,
              let files = document["files"] as? [[String: Any]], (1...256).contains(files.count) else { return nil }
        return files
    }

    private init?(_ file: [String: Any], name: String) {
        guard file.count == 4, let type = file["media_type"] as? String, type == Self.expectedType(name),
              let count = Self.integer(file["bytes"]), (0...Self.byteLimit).contains(count),
              let digest = file["sha256"] as? String, EvidenceTarget.isDigest(digest) else { return nil }
        (mediaType, bytes, sha256) = (type, count, digest)
    }

    private static func integer(_ value: Any?) -> Int? {
        guard let number = value as? NSNumber, ["i", "q"].contains(String(cString: number.objCType)) else { return nil }
        return number as? Int
    }

    private static func expectedType(_ name: String) -> String? {
        guard let first = name.utf8.first, letters.contains(first), name.utf8.count <= 128, !name.contains(".."),
              name.utf8.allSatisfy({ letters.contains($0) || marks.contains($0) }) else { return nil }
        if name == "index.html" { return "text/html; charset=utf-8" }
        if name == "manifest.webmanifest" { return "application/manifest+json; charset=utf-8" }
        if name.hasSuffix(".js") { return "text/javascript; charset=utf-8" }
        if name.hasSuffix(".css") { return "text/css; charset=utf-8" }
        return name.hasSuffix(".wasm") ? "application/wasm" : nil
    }

    package func verifiedData(_ name: String, at root: URL) -> Data? {
        guard let body = Self.read(name, at: root, limit: bytes), body.count == bytes, body.sha256 == sha256 else { return nil }
        return body
    }

    /// Check the open descriptor, then hash the same unmapped bytes that will reach WebKit.
    package static func read(_ name: String, at root: URL, limit: Int) -> Data? {
        let folder = open(root.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard folder >= 0 else { return nil }
        defer { close(folder) }
        let fd = openat(folder, name, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK)
        guard fd >= 0 else { return nil }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_size <= limit else { return nil }
        do {
            let data = try handle.read(upToCount: limit + 1) ?? Data()
            return data.count == info.st_size ? data : nil
        } catch { return nil }
    }
}

/// Process-wide cache of verified WebApp snapshots keyed by `(canonical root path, manifest SHA-256 pin)`.
/// Verifies once off `@MainActor`; failures are never cached so Retry always re-checks disk.
package enum WebBundleStore {
    package struct File: Sendable {
        package let mediaType: String
        package let body: Data
    }

    package struct Snapshot: Sendable {
        package let root: URL
        package let pin: String
        package let files: [String: File]
    }

    private struct Key: Hashable, Sendable { let path: String; let pin: String }
    private struct State {
        var verified: [Key: Snapshot] = [:]
        var inFlight: [Key: Task<Snapshot?, Never>] = [:]
        var verifications = 0
    }

    private static let state = OSAllocatedUnfairLock(initialState: State())

    package static var verificationCount: Int { state.withLock { $0.verifications } }

    package static func cached(root: URL, pin: String) -> Snapshot? {
        state.withLock { $0.verified[Key(path: root.standardizedFileURL.path, pin: pin)] }
    }

    package static func verify(root: URL, pin: String) async -> Snapshot? {
        let standard = root.standardizedFileURL, key = Key(path: standard.path, pin: pin)
        let task: Task<Snapshot?, Never>? = state.withLock { cache in
            if cache.verified[key] != nil { return nil }
            if let existing = cache.inFlight[key] { return existing }
            let work = Task.detached(priority: .userInitiated) { loadVerified(root: standard, pin: pin) }
            cache.inFlight[key] = work
            return work
        }
        guard let task else { return cached(root: standard, pin: pin) }
        let verified = await task.value
        state.withLock { cache in
            if cache.inFlight[key] == task { cache.inFlight[key] = nil }
            if let verified { cache.verified[key] = verified }
        }
        return verified
    }

    package static func verifySync(root: URL, pin: String) -> Snapshot? {
        let standard = root.standardizedFileURL, key = Key(path: standard.path, pin: pin)
        if let hit = state.withLock({ $0.verified[key] }) { return hit }
        guard let verified = loadVerified(root: standard, pin: pin) else { return nil }
        state.withLock { $0.verified[key] = verified }
        return verified
    }

    package static func clearCache() { state.withLock { $0.verified.removeAll() } }

    private static func loadVerified(root: URL, pin: String) -> Snapshot? {
        state.withLock { $0.verifications += 1 }
        guard !pin.isEmpty, let raw = WebBundleAsset.read("asset-manifest.json", at: root, limit: 256 * 1024),
              raw.sha256 == pin, let inventory = WebBundleAsset.inventory(from: raw),
              let names = try? FileManager.default.contentsOfDirectory(atPath: root.path),
              Set(names) == Set(inventory.keys).union(["asset-manifest.json"]) else { return nil }
        var files: [String: File] = [:]
        files.reserveCapacity(inventory.count)
        for (name, asset) in inventory {
            guard let body = asset.verifiedData(name, at: root) else { return nil }
            files[name] = File(mediaType: asset.mediaType, body: body)
        }
        return Snapshot(root: root, pin: pin, files: files)
    }
}
