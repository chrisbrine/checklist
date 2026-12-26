import ChecklistTransport
import Foundation
import WebKit

extension WKSecurityOrigin {
    var isBundle: Bool { self.protocol == WebBundle.scheme && host == WebBundle.host && port == 0 }
}

extension WKFrameInfo {
    /// The one document of the bundle, in its main frame.
    var isShared: Bool {
        guard isMainFrame, let url = request.url, DesktopHost.document(url) else { return false }
        return securityOrigin.isBundle
    }
}

/// Bytes and pictures of a file that this view has shown. A handle names it, never a path.
extension DesktopHost {
    func binary(_ request: DesktopRequest) async throws -> Wire {
        let files = scheme.files, handle = request.fields["handle"] ?? ""
        switch request.operation {
        case .openOriginal:
            guard let path = request.fields["path"], path.hasPrefix("/v1/web/"),
                  let url = URL(string: "checklist-app://localhost" + path, encodingInvalidCharacters: false) else { throw WatchIssue.denied }
            let id = try await files.open(url)
            return ["handle": id, "bytes": try files.asset(id).bytes.count]
        case .release: files.release(handle); return [:]
        case .range:
            let asset = try await files.checkedAsset(handle)
            let offset = try request.integer("offset", through: asset.bytes.count)
            let count = try request.integer("length", through: VerifiedAsset.rangeLimit)
            guard count > 0, count <= asset.bytes.count - offset else { throw WatchIssue.denied }
            return ["bytes": asset.bytes[offset..<(offset + count)].base64EncodedString()]
        case .frame:
            guard !decoding else { throw WatchIssue.denied }
            decoding = true
            defer { decoding = false }
            let asset = try await files.checkedAsset(handle)
            let frame = try await DesktopFrame.decode(asset, at: request.integer("timeUs", through: DesktopFrame.maxTime))
            guard try await files.checkedAsset(handle) === asset else { throw WatchIssue.denied }
            return frame
        default: throw WatchIssue.denied
        }
    }
}
