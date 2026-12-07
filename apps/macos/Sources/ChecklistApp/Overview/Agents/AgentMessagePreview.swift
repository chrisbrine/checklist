import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct AgentMessagePreview: View {
    let message: AgentMessage
    let load: () async throws -> String
    let close: () -> Void
    @State private var bodyText: WatchLoad<String> = .loading

    package init(message: AgentMessage, load: @escaping () async throws -> String, close: @escaping () -> Void) {
        self.message = message
        self.load = load
        self.close = close
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Message").font(.title2)
            switch bodyText {
            case .loading:
                text(message.preview)
                ProgressView("Loading full message…").controlSize(.small)
            case .loaded(let body):
                text(body)
            case .failed(.denied):
                Text("Access to this message was denied.")
            case .failed(.missing):
                Text("This message is no longer available.")
            case .failed:
                text(message.preview)
                if message.truncated { Text("Full message unavailable. Showing the preview.").foregroundStyle(.secondary) }
            }
            Button("Close", action: close).keyboardShortcut(.cancelAction)
        }
        .padding().frame(minWidth: 450, minHeight: 260)
        .task {
            do {
                bodyText = .loaded(try await load())
            } catch is CancellationError {
                if !Task.isCancelled { bodyText = .failed(.stale) }
            } catch {
                if !Task.isCancelled { bodyText = .failed(WatchIssue(error)) }
            }
        }
    }

    private func text(_ body: String) -> some View {
        ScrollView { Text(verbatim: body).frame(maxWidth: .infinity, alignment: .leading) }
            .textSelection(.enabled)
    }
}
