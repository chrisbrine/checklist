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
            RevocationRow(watcher: watcher).id(grant)
        }
    }
}

private struct RevocationRow: View {
    let watcher: WatchModel
    @State private var status: RevocationStatus?
    @State private var revision = UUID()
    @State private var issue: String?
    @State private var checking = false
    @State private var result: String?

    var body: some View {
        VStack {
            if let status { row(status) }
        }
        .task(id: revision) {
            let next = try? await RevocationStatus.first(in: watcher)
            if !Task.isCancelled { status = next }
        }
        .onReceive(NotificationCenter.default.publisher(for: RevocationStatus.changed).receive(on: RunLoop.main)) { _ in
            if !checking && result == nil { reset() }
        }
    }

    private func row(_ status: RevocationStatus) -> some View {
        HStack {
            Label(result ?? "Revoking access for \(status.label)", systemImage: result == nil ? "clock" : "info.circle")
            Button("Copy command ID", systemImage: "doc.on.doc") {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(status.id, forType: .string)
            }
            .labelStyle(.iconOnly).help("Copy command ID \(status.id)")
            Spacer()
            if let issue { Text(issue) }
            controls(status)
        }
        .checklistFont(.caption).padding(Spacing.control).background(.bar)
    }

    @ViewBuilder private func controls(_ status: RevocationStatus) -> some View {
        if result != nil { Button("Dismiss") { reset() } }
        else { Button("Check status") { Task { await check(status) } }.disabled(checking) }
    }

    private func reset() {
        status = nil
        result = nil
        issue = nil
        revision = UUID()
    }

    private func check(_ status: RevocationStatus) async {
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
        } catch ClientError.stale { reset() }
        catch { issue = computerActionIssue(error) }
    }
}
