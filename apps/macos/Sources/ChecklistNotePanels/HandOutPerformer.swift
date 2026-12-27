import AppKit
import ChecklistTicketIntents
import ChecklistTicketPanels
import Foundation

/// External-app and pasteboard boundary invoked ONLY after a fresh guarded native press.
package protocol HandOutPerforming: Sendable {
    @MainActor func openURL(_ url: URL)
    @MainActor func openFile(_ url: URL, application: URL?)
    @MainActor func revealInFinder(_ url: URL)
    @MainActor func copyText(_ text: String)
}

/// Real AppKit implementation using `NSWorkspace` and `NSPasteboard`.
package struct LiveHandOutPerformer: HandOutPerforming {
    package init() {}

    @MainActor
    package func openURL(_ url: URL) {
        NSWorkspace.shared.open(url)
    }

    @MainActor
    package func openFile(_ url: URL, application: URL?) {
        if let application {
            NSWorkspace.shared.open([url], withApplicationAt: application, configuration: NSWorkspace.OpenConfiguration())
        } else {
            NSWorkspace.shared.open(url)
        }
    }

    @MainActor
    package func revealInFinder(_ url: URL) {
        NSWorkspace.shared.activateFileViewerSelecting([url])
    }

    @MainActor
    package func copyText(_ text: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }
}

/// Formats a verified HTTPS link for the native hand-out panel:
/// host separated for bold rendering, bidi marks stripped, and non-ASCII characters explicitly shown encoded.
package enum HandOutLinkDisplay {
    package struct Parts: Equatable, Sendable {
        package let scheme: String
        package let host: String
        package let remainder: String
        package let asciiEncoded: String?
    }

    package static func format(_ link: VerifiedLink) -> Parts {
        let components = URLComponents(url: link.url, resolvingAgainstBaseURL: false)
        let scheme = (components?.scheme ?? "https").lowercased() + "://"
        let host = TicketPanelText.plain(components?.host ?? "")
        let port = components?.port.map { ":\($0)" } ?? ""
        let path = TicketPanelText.plain(components?.path ?? "")
        let query = components?.query.map { "?" + TicketPanelText.plain($0) } ?? ""
        let fragment = components?.fragment.map { "#" + TicketPanelText.plain($0) } ?? ""
        let remainder = port + path + query + fragment
        let raw = scheme + host + remainder
        let hasNonASCII = raw.unicodeScalars.contains { $0.value < 0x21 || $0.value > 0x7E }
        let encoded = hasNonASCII ? percentEncodedASCII(link.url, components: components) : nil
        return Parts(scheme: scheme, host: host, remainder: remainder, asciiEncoded: encoded)
    }

    private static func percentEncodedASCII(_ url: URL, components: URLComponents?) -> String {
        let encHost = components?.percentEncodedHost ?? url.host() ?? ""
        let port = components?.port.map { ":\($0)" } ?? ""
        let encPath = components?.percentEncodedPath ?? ""
        let encQuery = components?.percentEncodedQuery.map { "?" + $0 } ?? ""
        let encFrag = components?.percentEncodedFragment.map { "#" + $0 } ?? ""
        let candidate = "https://\(encHost)\(port)\(encPath)\(encQuery)\(encFrag)"
        return asciiEscape(candidate)
    }

    private static func asciiEscape(_ text: String) -> String {
        var result = ""
        for scalar in text.unicodeScalars {
            if scalar.value >= 0x21 && scalar.value <= 0x7E {
                result.unicodeScalars.append(scalar)
            } else {
                for byte in String(scalar).utf8 {
                    result += String(format: "%%%02X", byte)
                }
            }
        }
        return result
    }
}
