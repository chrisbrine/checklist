import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import Foundation
import Observation
import SwiftUI

package struct WorkspaceAdmission: Equatable, Sendable {
    package struct Change: Identifiable, Equatable, Sendable {
        package let id: String
        package let project: String?
        package let method: String
        package let state: String

        package init(_ row: WatchValue, pending: Bool) throws {
            id = try row.requiredText("command_id")
            project = row["project_id"].string
            method = try row.requiredText("method")
            state = pending ? try row.requiredText("state") : "succeeded"
            guard UUID(uuidString: id) != nil, row["project_id"] == .null || project?.isEmpty == false,
                  pending ? ["queued", "running"].contains(state) : row["terminal_at"].string != nil
            else { throw ClientError.invalidResponse }
        }
    }

    package let readOnly: Bool
    package let pendingCount: Int64
    package let pending: [Change]
    package let lastChange: Change?
    package var hasContent: Bool { readOnly || pendingCount > 0 || lastChange != nil }

    package static func read(_ client: ChecklistClient, namespace: String) async throws -> Self {
        let value = try await client.ownerRead(["v1", "workspace"],
                                             arguments: [.init(name: "surface", value: "admission")],
                                             namespace: namespace, reusable: true)
        return try Self(value)
    }

    package init(_ value: WatchValue) throws {
        guard value["workspace_version"].integer == 1, value["surface"].string == "admission",
              let mode = value["write_admission"].string, ["writable", "read_only"].contains(mode),
              let count = value["pending_count"].integer else { throw ClientError.invalidResponse }
        pending = try value.requireArray("pending").map { try Change($0, pending: true) }
        guard count >= Int64(pending.count), Set(pending.map(\.id)).count == pending.count else {
            throw ClientError.invalidResponse
        }
        pendingCount = count
        readOnly = mode == "read_only"
        lastChange = value["last_change"] == .null ? nil : try Change(value["last_change"], pending: false)
    }
}

@Observable @MainActor
package final class WorkspaceAdmissionModel {
    package private(set) var feed: WorkspaceAdmission?
    package private(set) var issue: WatchIssue?
    package private(set) var revision: UUID?
    @ObservationIgnored private let namespace = UUID().uuidString
    @ObservationIgnored private var request = UUID()
    @ObservationIgnored private var unavailableScope: InstallationScope?
    @ObservationIgnored private var scope: InstallationScope?

    package init() {}

    package func refresh(_ client: ChecklistClient, revision: UUID) async {
        let stamp = UUID()
        request = stamp
        if issue != nil { issue = nil }
        do {
            let scope = try await client.currentScope()
            guard isCurrent(stamp) else { return }
            if self.scope != scope, feed != nil { feed = nil }
            if unavailableScope != scope { try await load(client, scope: scope, stamp: stamp) }
        } catch is CancellationError {
            return
        } catch {
            handleFailure(error, stamp: stamp)
        }
        if isCurrent(stamp), self.revision != revision { self.revision = revision }
    }

    private func handleFailure(_ error: Error, stamp: UUID) {
        guard isCurrent(stamp) else { return }
        if feed != nil { feed = nil }
        let next = WatchIssue(error)
        if issue != next { issue = next }
    }

    private func load(_ client: ChecklistClient, scope: InstallationScope, stamp: UUID) async throws {
        do {
            let current = try await WorkspaceAdmission.read(client, namespace: namespace)
            guard try await client.currentScope() == scope, isCurrent(stamp) else { return }
            self.scope = scope
            if feed != current { feed = current }
        } catch let error as ClientError where error.isUnavailableProjection {
            if isCurrent(stamp) { unavailableScope = scope }
        }
    }

    package func recover(_ change: WorkspaceAdmission.Change, using client: ChecklistClient) async throws -> OwnerResult {
        let stamp = request
        let target = feed?.lastChange?.id == change.id ? feed?.lastChange : feed?.pending.first { $0.id == change.id }
        guard let scope, let target else { throw ClientError.stale }
        let result = try await OwnerResult.recover(target.id, project: target.project, using: client, scope: scope)
        guard isCurrent(stamp) else { throw ClientError.stale }
        return result
    }

    private func isCurrent(_ stamp: UUID) -> Bool { request == stamp && !Task.isCancelled }
}

package struct WorkspaceAdmissionBar: View {
    let watcher: WatchModel
    @State private var model = WorkspaceAdmissionModel()
    @State private var receiptMessage: String?
    @State private var localCommandToken = UUID()

    package init(watcher: WatchModel) { self.watcher = watcher }

    package var body: some View {
        Group {
            if watcher.status == .current, model.revision != nil {
                if let feed = model.feed, feed.hasContent { feedBar(feed) }
                if let issue = model.issue { notice(issue.title, symbol: "exclamationmark.circle") }
            }
        }
        .task(id: refreshKey) {
            if refreshKey != nil, let client = watcher.client { await model.refresh(client, revision: UUID()) }
        }
        .onChange(of: refreshKey) { receiptMessage = nil }
        .onReceive(NotificationCenter.default.publisher(for: ChecklistClient.ownerCommandChanged).receive(on: DispatchQueue.main)) { note in
            if let client = watcher.client, note.object as AnyObject? === client { localCommandToken = UUID() }
        }
        .alert("Command status", isPresented: Binding(get: { receiptMessage != nil }, set: { if !$0 { receiptMessage = nil } })) {
            Button("OK") { receiptMessage = nil }
        } message: { Text(receiptMessage ?? "").textSelection(.enabled) }
    }

    private struct RefreshKey: Equatable {
        let invalidation: UUID
        let localCommand: UUID
    }

    private var refreshKey: RefreshKey? {
        guard watcher.status == .current else { return nil }
        let activeBanner = model.feed?.readOnly == true || (model.feed?.pendingCount ?? 0) > 0 || model.issue != nil
        return RefreshKey(invalidation: activeBanner ? watcher.invalidationID : watcher.admissionInvalidationID,
                          localCommand: localCommandToken)
    }

    private func feedBar(_ feed: WorkspaceAdmission) -> some View {
        HStack {
            if feed.readOnly { Label("The workspace is read-only", systemImage: "lock.clock") }
            if feed.pendingCount > 0 { Label("\(feed.pendingCount) queued or running", systemImage: "clock") }
            Spacer()
            if feed.lastChange != nil || !feed.pending.isEmpty { receiptMenu(feed) }
        }
        .checklistFont(.caption)
        .padding(Spacing.control)
        .background(.bar)
        .accessibilityIdentifier("writeAdmissionBanner")
    }

    private func receiptMenu(_ feed: WorkspaceAdmission) -> some View {
        Menu("Command status") {
            if let last = feed.lastChange { receiptButton("Check the last change", change: last) }
            ForEach(feed.pending) { change in
                receiptButton("\(change.method) · \(change.state.capitalized)", change: change)
            }
        }
        .fixedSize()
    }

    private func receiptButton(_ title: String, change: WorkspaceAdmission.Change) -> some View {
        Button(title) { Task { await recover(change) } }
    }

    private func recover(_ change: WorkspaceAdmission.Change) async {
        guard let client = watcher.client, let revision = refreshKey else { return }
        let message: String
        do {
            let result = try await model.recover(change, using: client)
            let status = result.isPending ? "Awaiting a receipt" : "Change saved"
            message = "\(status)\n\(result.id)"
        } catch {
            message = WatchIssue(error).title
        }
        if refreshKey == revision, watcher.client === client { receiptMessage = message }
    }

    private func notice(_ text: String, symbol: String) -> some View {
        Label(text, systemImage: symbol).checklistFont(.caption).padding(Spacing.control)
    }
}
