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
            return ["handle": id, "bytes": try files.asset(id).count]
        case .release: files.release(handle); return [:]
        case .range:
            let asset = try await files.checkedAsset(handle)
            let offset = try request.integer("offset", through: asset.count)
            let count = try request.integer("length", through: VerifiedAsset.rangeLimit)
            guard count > 0, count <= asset.count - offset else { throw WatchIssue.denied }
            return ["bytes": try asset.slice(offset..<(offset + count)).base64EncodedString()]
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

    /// Streams raw binary frames and byte ranges directly over the scheme handler without Base64 IPC strings.
    func binaryResponse(_ url: URL, request: URLRequest) async throws -> WebBundle.Reply {
        let parts = url.path(percentEncoded: true).split(separator: "/", omittingEmptySubsequences: true).map(String.init)
        guard parts.count == 3, parts[0] == "_desktop", let handle = parts[2].removingPercentEncoding,
              !handle.isEmpty else { throw WatchIssue.denied }
        let items = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems ?? []
        switch parts[1] {
        case "frame":
            guard let raw = items.first(where: { $0.name == "timeUs" })?.value,
                  let timeUs = Int(raw), (0...DesktopFrame.maxTime).contains(timeUs) else { throw WatchIssue.denied }
            return try await binaryFrame(handle: handle, timeUs: timeUs)
        case "range":
            return try await binaryRange(handle: handle, items: items, header: request.value(forHTTPHeaderField: "Range"))
        default: throw WatchIssue.denied
        }
    }

    private func binaryFrame(handle: String, timeUs: Int) async throws -> WebBundle.Reply {
        guard !decoding else { throw WatchIssue.denied }
        decoding = true
        defer { decoding = false }
        let asset = try await scheme.files.checkedAsset(handle)
        let decoded = try await DesktopFrame.decodeRaw(asset, at: timeUs)
        guard try await scheme.files.checkedAsset(handle) === asset else { throw WatchIssue.denied }
        let base = ["Cache-Control": "no-store", "X-Content-Type-Options": "nosniff",
                    "Content-Security-Policy": "default-src 'none'; sandbox"]
        switch decoded {
        case .end:
            return .init(status: 204, headers: base.merging(["X-Checklist-End": "1"]) { $1 }, body: Data())
        case .frame(let f):
            let headers = base.merging([
                "Content-Type": "application/octet-stream", "Content-Length": String(f.bytes.count),
                "X-Checklist-Width": String(f.width), "X-Checklist-Height": String(f.height),
                "X-Checklist-Stride": String(f.stride), "X-Checklist-Time-Us": String(f.timeUs),
                "X-Checklist-Duration-Us": String(f.durationUs),
            ]) { $1 }
            return .init(status: 200, headers: headers, body: f.bytes)
        }
    }

    private func binaryRange(handle: String, items: [URLQueryItem], header: String?) async throws -> WebBundle.Reply {
        let asset = try await scheme.files.checkedAsset(handle)
        if let header { return asset.response(header) }
        guard let rawOff = items.first(where: { $0.name == "offset" })?.value,
              let rawLen = items.first(where: { $0.name == "length" })?.value,
              let offset = Int(rawOff), let length = Int(rawLen),
              (0...asset.count).contains(offset), (1...VerifiedAsset.rangeLimit).contains(length),
              length <= asset.count - offset else { throw WatchIssue.denied }
        let body = try asset.slice(offset..<(offset + length))
        let headers = ["Content-Type": "application/octet-stream", "Content-Length": String(body.count),
                       "Cache-Control": "no-store", "X-Content-Type-Options": "nosniff",
                       "Content-Security-Policy": "default-src 'none'; sandbox"]
        return .init(status: 200, headers: headers, body: body)
    }
}
