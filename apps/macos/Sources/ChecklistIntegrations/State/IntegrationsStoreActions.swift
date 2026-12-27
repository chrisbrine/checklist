import Foundation
import SwiftUI

/// Posts VoiceOver announcements using SwiftUI `AccessibilityNotification.Announcement` (§F #30).
@MainActor
public enum IntegrationVoiceOver {
    public static func announce(_ message: String) {
        guard !message.isEmpty else { return }
        AccessibilityNotification.Announcement(message).post()
    }
}

/// Mutations, receipt recovery and sheet factories for `IntegrationsStore`.
@MainActor
public extension IntegrationsStore {
    func updateInterval(hours: Int?) async {
        intervalError = nil; actionError = nil
        if let hours, !(Self.minIntervalHours...Self.maxIntervalHours).contains(hours) {
            intervalError = "Enter 24 to 720 hours."; postAnnouncement("Enter 24 to 720 hours."); return
        }
        savingInterval = true; defer { savingInterval = false }
        do {
            let saved = try await client.saveSettings(SaveIntegrationSettingsRequest(intervalHours: hours, expectedRevision: status.settingsRevision))
            status.intervalHours = saved.intervalHours; status.settingsRevision = saved.settingsRevision
            showingCustomInterval = false; customIntervalText = ""; isStale = false
            await refresh()
        } catch { handleIntervalError(error) }
    }

    func saveCustomInterval() async {
        let trimmed = customIntervalText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let hours = Int(trimmed), (Self.minIntervalHours...Self.maxIntervalHours).contains(hours) else {
            intervalError = "Enter 24 to 720 hours."; postAnnouncement("Enter 24 to 720 hours."); return
        }
        await updateInterval(hours: hours)
    }

    func cancelCustomInterval() { showingCustomInterval = false; customIntervalText = ""; intervalError = nil }

    func startGlobalCheck() async {
        guard status.activeRun?.state.isActive != true else { return }
        startingCheckScope = "global"; actionError = nil; defer { startingCheckScope = nil }
        do {
            _ = try await client.startCheck(StartCheckRequest(scope: .global))
            postAnnouncement("Check started."); await refresh()
        } catch { await handleMutationError(error) }
    }

    func startProjectCheck(projectID: String) async {
        guard !isProjectCoveredByActiveCheck(projectID) else { return }
        startingCheckScope = projectID; actionError = nil; defer { startingCheckScope = nil }
        do {
            let started = try await client.startCheck(StartCheckRequest(scope: .project, projectID: projectID))
            recordStartedProjectCheck(projectID: projectID, runID: started.runID)
            postAnnouncement("Check started."); await refresh(eventProjectID: projectID)
        } catch { await handleMutationError(error) }
    }

    func validateConnection(_ connection: IntegrationConnection) async {
        validatingConnectionIDs.insert(connection.id); actionError = nil
        defer { validatingConnectionIDs.remove(connection.id) }
        do {
            let response = try await client.editConnection(
                EditConnectionRequest(connectionID: connection.id, expectedRevision: connection.revision, validateOnly: true)
            )
            replaceConnection(response.connection)
            let name = provider(for: response.connection.providerID)?.displayName ?? response.connection.providerID
            postAnnouncement(response.connection.state == .active ? "\(name) access verified." : "\(name) needs attention.")
        } catch { await handleMutationError(error) }
    }

    func disconnectConnection(_ connection: IntegrationConnection) async {
        actionError = nil
        do {
            _ = try await client.disconnect(DisconnectAccountRequest(connectionID: connection.id, expectedRevision: connection.revision))
            await refresh()
        } catch { await handleMutationError(error) }
    }

    func removeLink(_ link: IntegrationLink) async {
        actionError = nil
        do {
            try await client.removeLink(RemoveLinkRequest(linkID: link.id, projectID: link.projectID, expectedRevision: link.revision))
            await refresh()
        } catch { await handleMutationError(error) }
    }

    func resumeAllPausedLinks() async {
        resumingLinks = true; actionError = nil; defer { resumingLinks = false }
        do { _ = try await client.resumeLinks(ResumeLinksRequest()); await refresh() }
        catch { await handleMutationError(error) }
    }

    func checkUncertainReceipt() async {
        guard let commandID = uncertainCommandID else { return }
        do {
            let outcome = try await client.recoverCommandReceipt(commandID: commandID)
            applyRecoveryOutcome(outcome)
            if outcome == .committed { await refresh() }
        } catch {
            let msg = IntegrationCopy.clientErrorMessage(error)
            actionError = msg; postAnnouncement(msg)
        }
    }

    func makeAddAccountViewModel(
        editing connection: IntegrationConnection? = nil, preferredMethod: SetupMethodKind? = nil,
        openURL: @escaping @MainActor (URL) -> Void = { _ in }
    ) -> AddAccountViewModel {
        let config = AddAccountConfig(editing: connection, preferredMethod: preferredMethod, openURL: openURL, announce: announce)
        return AddAccountViewModel(client: client, providers: enabledProviders, config: config)
    }

    func makeLinkProjectViewModel(
        preselectedProjectID: String? = nil, preselectedConnectionID: String? = nil, editing link: IntegrationLink? = nil
    ) -> LinkProjectViewModel {
        var config = LinkProjectConfig(
            providers: providers, connections: activeConnections, projects: projects.filter { !$0.archived },
            preselectedProjectID: preselectedProjectID, preselectedConnectionID: preselectedConnectionID
        )
        config.existingLinks = links; config.loadProjectEpics = loadProjectEpics
        config.loadProjectGitRemotes = loadProjectGitRemotes; config.announce = announce
        return LinkProjectViewModel(client: client, config: config, editing: link)
    }

    internal func clearOnAccessRefused() {
        accessRefused = true; hasSuccessfulOverview = false
        providers = []; connections = []; links = []; activeProjectRuns = [:]; trackedCheckProjectIDs = []
        status = IntegrationStatusSnapshot(); sectionErrors = [:]; actionError = nil; intervalError = nil
    }

    private func handleIntervalError(_ error: Error) {
        if let wire = error as? IntegrationsClientError {
            if wire.isAccessRefused { clearOnAccessRefused(); return }
            if wire.isRevisionConflict {
                let msg = IntegrationCopy.clientErrorMessage(error)
                intervalError = msg; postAnnouncement(msg); Task { await refresh() }; return
            }
            if let cmdID = wire.uncertainCommandID {
                uncertainCommandID = cmdID; uncertainMessage = "Checklist is not sure this change arrived."
                postAnnouncement("Checklist is not sure this change arrived."); return
            }
            if wire == .offline { isStale = true }
        }
        let msg = IntegrationCopy.clientErrorMessage(error); intervalError = msg; postAnnouncement(msg)
    }

    private func handleMutationError(_ error: Error) async {
        if let wire = error as? IntegrationsClientError {
            if wire.isAccessRefused { clearOnAccessRefused(); return }
            if wire.isRevisionConflict {
                let msg = IntegrationCopy.clientErrorMessage(error)
                actionError = msg; postAnnouncement(msg); await refresh(); return
            }
            if let cmdID = wire.uncertainCommandID {
                uncertainCommandID = cmdID; uncertainMessage = "Checklist is not sure this change arrived."
                postAnnouncement("Checklist is not sure this change arrived."); return
            }
            if wire == .offline { isStale = true }
        }
        let msg = IntegrationCopy.clientErrorMessage(error); actionError = msg; postAnnouncement(msg)
    }

    private func applyRecoveryOutcome(_ outcome: CommandRecoveryOutcome) {
        switch outcome {
        case .committed: uncertainCommandID = nil; uncertainMessage = nil
        case .pending: uncertainMessage = "Still waiting for the server reply."
        case .absent:
            uncertainCommandID = nil; uncertainMessage = nil
            let msg = "The server did not receive the last change. Try again."
            actionError = msg; postAnnouncement(msg)
        case .rejected:
            uncertainCommandID = nil; uncertainMessage = nil
            let msg = "The server refused that change. Review and try again."
            actionError = msg; postAnnouncement(msg)
        }
    }

    private func replaceConnection(_ updated: IntegrationConnection) {
        if let idx = connections.firstIndex(where: { $0.id == updated.id }) { connections[idx] = updated }
        else { connections.append(updated) }
    }
}
