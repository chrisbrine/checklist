import AppKit
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct RevocationStatusBar: View {
    let watcher: WatchModel

    package init(watcher: WatchModel) { self.watcher = watcher }

    package var body: some View {
        if let grant = RevocationGrant(watcher) {
            RevocationList(watcher: watcher).id(grant)
        }
    }
}

private struct RevocationList: View {
    let watcher: WatchModel
    @State private var statuses = [RevocationStatus]()
    @State private var revision = UUID()

    var body: some View {
        VStack(spacing: 0) {
            if statuses.count > 2 {
                ScrollView { rows }.frame(maxHeight: 140)
            } else { rows }
        }
        .task(id: revision) {
            let next = try? await RevocationStatus.available(in: watcher)
            if !Task.isCancelled { statuses = next ?? [] }
        }
        .onReceive(NotificationCenter.default.publisher(for: RevocationStatus.changed).receive(on: RunLoop.main)) { _ in
            revision = UUID()
        }
    }

    private func dismiss(_ status: RevocationStatus) {
        statuses.removeAll { $0.id == status.id }
    }

    private var rows: some View {
        VStack(spacing: 0) {
            ForEach(statuses, id: \.id) { status in
                RevocationRow(watcher: watcher, status: status) {
                    dismiss(status)
                }
            }
        }
    }
}

private struct RevocationRow: View {
    let watcher: WatchModel
    let status: RevocationStatus
    let dismiss: () -> Void
    @State private var issue: String?
    @State private var checking = false
    @State private var result: String?

    var body: some View {
        HStack {
            Label(result ?? "Revoking access for \(status.label)", systemImage: result == nil ? "clock" : "info.circle")
            Button("Copy command ID", systemImage: "doc.on.doc") {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(status.id, forType: .string)
            }
            .labelStyle(.iconOnly).help("Copy command ID \(status.id)")
            Spacer()
            if let issue { Text(issue) }
            controls
        }
        .checklistFont(.caption).padding(Spacing.control).background(.bar)
    }

    @ViewBuilder private var controls: some View {
        if result != nil { Button("Dismiss") { dismiss() } }
        else { Button("Check status") { Task { await check() } }.disabled(checking) }
    }

    private func check() async {
        guard !checking else { return }
        checking = true
        defer { checking = false }
        do {
            issue = nil
            let receipt = try await status.check(in: watcher)
            if receipt.isPending { issue = "Still waiting for a receipt." }
            else { result = "Access revoked for \(status.label)" }
        } catch let refusal as RevocationStatus.Refusal {
            result = "Couldn’t revoke access for \(status.label). \(refusal.message)"
        } catch ClientError.stale { dismiss() }
        catch { issue = computerActionIssue(error) }
    }
}
