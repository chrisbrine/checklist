import AppKit

@MainActor package enum NativeApplication {
    package enum Issue: LocalizedError {
        case appUnavailable(String), openFailed(String), clipboard

        package var errorDescription: String? {
            switch self {
            case .appUnavailable(let provider): "\(provider) is unavailable on this Mac."
            case .openFailed(let provider): "Could not open \(provider)."
            case .clipboard: "The instruction could not be copied."
            }
        }
    }

    package static func open(_ provider: ContinuationProvider, link: URL? = nil) async throws {
        guard let bundleID = provider.bundleID,
              let app = NSWorkspace.shared.urlForApplication(withBundleIdentifier: bundleID) else {
            throw Issue.appUnavailable(provider.title)
        }
        let configuration = NSWorkspace.OpenConfiguration()
        do {
            if let link {
                _ = try await NSWorkspace.shared.open([link], withApplicationAt: app, configuration: configuration)
            } else {
                _ = try await NSWorkspace.shared.openApplication(at: app, configuration: configuration)
            }
        } catch let error as CancellationError { throw error }
        catch { throw Issue.openFailed(provider.title) }
    }

    package static func copy(_ text: String) throws {
        NSPasteboard.general.clearContents()
        guard NSPasteboard.general.setString(text, forType: .string) else { throw Issue.clipboard }
    }
}
