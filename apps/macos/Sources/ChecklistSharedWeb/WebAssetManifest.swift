import ChecklistEvidence
import ChecklistTransport
import Darwin
import Foundation

/// The build's internal release inventory. No URL ever addresses the manifest itself.
struct WebAsset: Sendable {
    let mediaType: String
    let bytes: Int
    let sha256: String

    private static let required: Set<String> = [
        "index.html", "style.css", "manifest.webmanifest", "checklist_web_core.js", "checklist_web_core_bg.wasm", "main.js",
    ]

    // Bytes and no regular expressions: with those this list took 50 ms of the time until a page opens.
    private static let letters = Set("0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz".utf8), marks = Set("._-".utf8)

    static func inventory(at root: URL) -> [String: Self]? {
        guard let raw = read("asset-manifest.json", at: root, limit: 256 * 1024),
              let files = entries(raw) else { return nil }
        var inventory: [String: Self] = [:]
        var rows: [String] = []
        var previous = ""
        for file in files {
            guard let name = file["path"] as? String, previous < name, let asset = Self(file, name: name) else { return nil }
            inventory[name] = asset
            rows.append(asset.releaseRow(name))
            previous = name
        }
        // The packager emits one exact spelling. Matching it byte for byte rules out
        // duplicate keys and trailing commas without a second parse or a JS context.
        let release = #"{"schema_version":1,"files":[\#(rows.joined(separator: ","))]}"# + "\n"
        guard raw.elementsEqual(release.utf8) || (try? CanonicalJSON.encode(raw)) != nil else { return nil }
        return required.isSubset(of: inventory.keys) ? inventory : nil
    }

    // The closed filename alphabet, fixed media types and lower-case hex need no JSON escaping.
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
              let count = Self.integer(file["bytes"]), (0...WebBundle.byteLimit).contains(count),
              let digest = file["sha256"] as? String, EvidenceTarget.isDigest(digest) else { return nil }
        mediaType = type
        bytes = count
        sha256 = digest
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
        if name.hasSuffix(".wasm") { return "application/wasm" }
        return nil
    }

    func verifiedData(_ name: String, at root: URL) -> Data? {
        guard let body = Self.read(name, at: root, limit: bytes), body.count == bytes, body.sha256 == sha256 else { return nil }
        return body
    }

    /// Check the open descriptor, then hash the same unmapped bytes that will reach WebKit.
    static func read(_ name: String, at root: URL, limit: Int) -> Data? {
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
