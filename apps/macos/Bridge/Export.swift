import AppKit
import WebKit

// Save only the owner UI's explicit archive and receipt links. The web page never
// receives a local path. No general navigation or download permission is needed.
@MainActor enum Export {
    static func save(_ request: [String: Any], from web: WKWebView) async throws {
        guard let name = request["name"] as? String, allowed(name),
              let size = request["size"] as? Int, size > 0 else { throw ClientError.credentialMismatch }
        let picker = NSSavePanel()
        picker.nameFieldStringValue = name
        guard picker.runModal() == .OK, let target = picker.url else { return }
        let manager = FileManager.default
        let folder = try manager.url(for: .itemReplacementDirectory, in: .userDomainMask,
                                     appropriateFor: target, create: true)
        defer { try? manager.trashItem(at: folder, resultingItemURL: nil) }
        let file = folder.appending(path: name)
        try Data().write(to: file, options: .withoutOverwriting)
        try manager.setAttributes([.posixPermissions: 0o600], ofItemAtPath: file.path)
        try await write(file, web: web, size: size)
        if manager.fileExists(atPath: target.path) {
            _ = try manager.replaceItemAt(target, withItemAt: file)
        } else {
            try manager.moveItem(at: file, to: target)
        }
    }

    static func allowed(_ name: String) -> Bool {
        if name == "Checklist-project.json" || name == "Checklist-backup-receipt.json" { return true }
        let prefix = "Checklist-export-"
        guard name.hasPrefix(prefix), name.hasSuffix(".tar") else { return false }
        let id = String(name.dropFirst(prefix.count).dropLast(4))
        return id.isWireUUID
    }

    private static func write(_ file: URL, web: WKWebView, size: Int) async throws {
        let output = try FileHandle(forWritingTo: file)
        defer { try? output.close() }
        var offset = 0
        while offset < size {
            let length = min(size - offset, 256 * 1024)
            let value = try await web.callAsyncJavaScript(
                "return await window.checklistMacChunk(offset, length)",
                arguments: ["offset": offset, "length": length], in: nil, contentWorld: .page
            )
            guard let encoded = value as? String,
                  let bytes = Data(base64Encoded: encoded), bytes.count == length
            else { throw ClientError.credentialMismatch }
            try output.write(contentsOf: bytes)
            offset += length
        }
        try output.synchronize()
    }
}
