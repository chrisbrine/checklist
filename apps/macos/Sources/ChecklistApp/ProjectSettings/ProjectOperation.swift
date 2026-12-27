import ChecklistOwner
import ChecklistTransport
import Foundation
import Observation
import SwiftUI

package enum ProjectStep: Sendable {
    case finished(WatchValue)
    case pending(String, @Sendable (ProjectSettingsClient) async throws -> ProjectStep)

    static func send(_ command: ProjectCommand, through channel: ProjectSettingsClient) async throws -> Self {
        try await follow(channel.send(command), over: channel, project: command.project) { data, _ in .finished(data) }
    }

    static func follow(
        _ result: OwnerResult, over channel: ProjectSettingsClient, project: String?,
        next: @escaping @Sendable (WatchValue, ProjectSettingsClient) async throws -> Self
    ) async throws -> Self {
        switch result {
        case .committed(_, let data):
            try await channel.authorize()
            return try await next(data, channel)
        case .pending(let id):
            let scope = channel.scope
            return .pending(id, { channel in
                guard channel.scope == scope else { throw ClientError.stale }
                let resumed = try await channel.recover(id, project: project)
                do {
                    return try await Self.follow(resumed, over: channel, project: project, next: next)
                } catch {
                    throw ProjectContinuationFailure(cause: error)
                }
            })
        }
    }
}

struct ProjectContinuationFailure: Error {
    let cause: any Error
}

@MainActor
@Observable
final class ProjectOperation {
    private var lifetime = UUID()
    private var task: Task<Void, Never>?
    private var completion: ((WatchValue) -> Void)?
    private(set) var waiting: ProjectStep?
    private(set) var issue: String?

    var busy: Bool { task != nil }
    var blocked: Bool { busy || waiting != nil }
    var canDismiss: Bool { !blocked }

    func channel(for client: ChecklistClient) async throws -> ProjectSettingsClient {
        let context = lifetime
        let scope = try await client.currentScope()
        return ProjectSettingsClient(client: client, scope: scope, namespace: context, isCurrent: { [weak self] in
            await self?.belongs(to: context) == true
        })
    }

    private func belongs(to context: UUID) -> Bool { lifetime == context }

    func detach() {
        lifetime = UUID()
        task?.cancel()
        task = nil
    }

    func close() {
        detach()
        waiting = nil
        completion = nil
    }

    func run(
        _ client: ChecklistClient, start: @escaping @Sendable (ProjectSettingsClient) async throws -> ProjectStep,
        finished: @escaping (WatchValue) -> Void
    ) {
        guard !blocked else { return }
        completion = finished
        perform(client, start: start)
    }

    func recover(_ client: ChecklistClient) {
        guard !busy, case .pending(_, let resume) = waiting else { return }
        perform(client, start: resume)
    }

    private func perform(
        _ client: ChecklistClient, start: @escaping @Sendable (ProjectSettingsClient) async throws -> ProjectStep
    ) {
        issue = nil
        let context = lifetime
        task = Task {
            defer { if belongs(to: context) { task = nil } }
            do {
                let connection = try await channel(for: client)
                let result = try await start(connection)
                try await connection.authorize()
                settle(result)
            } catch {
                handle(error, context: context)
            }
        }
    }

    private func handle(_ error: any Error, context: UUID) {
        guard belongs(to: context) else { return }
        if error is ProjectReceiptFailure || error is ProjectContinuationFailure {
            waiting = nil
            completion = nil
        }
        if waiting == nil { completion = nil }
        issue = Self.message(error)
    }

    private func settle(_ step: ProjectStep) {
        switch step {
        case .finished(let data):
            waiting = nil
            let finished = completion
            completion = nil
            finished?(data)
        case .pending:
            waiting = step
        }
    }

    private static func message(_ error: any Error) -> String {
        switch error {
        case ClientError.stale: "The project or connection changed. Reopen settings to load the current version."
        case let failure as ProjectContinuationFailure: message(failure.cause)
        case let failure as ProjectReceiptFailure: failure.code ?? "The server refused the change."
        case ClientError.refused(_, let code): code ?? "The server refused the change."
        case let error as ProjectImageError: error.message
        default: WatchIssue(error).title
        }
    }
}

struct ProjectOperationFeedback: View {
    let operation: ProjectOperation
    let check: () -> Void

    var body: some View {
        if operation.busy { ProgressView().controlSize(.small).accessibilityLabel("Waiting for server") }
        if let issue = operation.issue { Text(issue).foregroundStyle(.secondary) }
        if case .pending(let id, _) = operation.waiting {
            HStack {
                Text("Waiting for the server’s result")
                    .help("Command " + id)
                Button("Check result", action: check).disabled(operation.busy)
            }
        }
    }
}
