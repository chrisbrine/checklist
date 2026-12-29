import ChecklistTransport
import SwiftUI

package struct ConnectionView: View {
    @Bindable var connection: ConnectionModel
    private var controlsDisabled: Bool { connection.busy || connection.retryingAutomatically }

    package init(connection: ConnectionModel) { self.connection = connection }

    package var body: some View {
        Form {
            serverSection
            if let identity = connection.identity { installation(identity).disabled(controlsDisabled) }
            authentication.disabled(controlsDisabled)
        }
        .formStyle(.grouped)
        .navigationTitle("Connection")
    }

    private var serverSection: some View {
        Section("Server") {
            TextField("HTTPS origin", text: $connection.originText)
                .textContentType(.URL).autocorrectionDisabled().disabled(connection.busy)
                .onSubmit(connectAction)
            Button(connectTitle, action: connectAction)
                .disabled(!connection.credentialsEnabled || connection.busy)
            LabeledContent("Status", value: connection.status).accessibilityIdentifier("connection-status")
        }
    }

    private var connectTitle: String {
        connection.bound && connection.streamStatus != .current ? "Reconnect" : "Connect"
    }

    private func connectAction() { Task { await connection.connect() } }
    private func refreshAction() { Task { await connection.refreshDesignation() } }
    private func prepareAction() { Task { await connection.preparePairing() } }
    private func loadReplacementAction() { Task { await connection.loadReplacementIdentity() } }
    private func acceptReplacementAction() { Task { await connection.acceptReplacement() } }
    private func pairAction() { Task { await connection.pair() } }

    private func installation(_ identity: ServiceIdentity) -> some View {
        Section("Installation") {
            LabeledContent("Server ID", value: identity.serverID)
            LabeledContent("Incarnation", value: identity.incarnation)
            LabeledContent("Version", value: identity.version)
            installationDetails(identity)
        }
        .textSelection(.enabled)
    }

    @ViewBuilder
    private func installationDetails(_ identity: ServiceIdentity) -> some View {
        if !identity.capabilities.isEmpty { LabeledContent("Capabilities", value: identity.capabilities.joined(separator: ", ")) }
        if connection.streamStatus == .current || connection.orchestrator != nil {
            LabeledContent("Orchestrator", value: connection.orchestrator?.title ?? "No designation")
        }
        if connection.streamStatus == .current { Button("Refresh", action: refreshAction) }
        if connection.pendingCount > 0 { LabeledContent("Pending command receipts", value: String(connection.pendingCount)) }
    }

    private var canPair: Bool { !connection.bound && connection.identity != nil }

    @ViewBuilder
    private var authentication: some View {
        if connection.canReplace { replacement }
        else if canPair, connection.fingerprint == nil { preparePairingSection }
        else if canPair { pairing }
    }

    private var preparePairingSection: some View {
        Section("Pair this Mac") { Button("Show device fingerprint", action: prepareAction) }
    }

    private var replacement: some View {
        Section("Installation changed") {
            Button("Show replacement identity", action: loadReplacementAction)
            if connection.identity != nil { replacementConfirm }
        }
    }

    @ViewBuilder
    private var replacementConfirm: some View {
        Toggle("I verified the replacement with my operator", isOn: $connection.verifiedServer)
        Button("Pair with replacement", action: acceptReplacementAction).disabled(!connection.verifiedServer)
    }

    private var pairing: some View {
        Section("Pair this Mac") {
            if let fingerprint = connection.fingerprint { pairingFields(fingerprint) }
        }
    }

    @ViewBuilder
    private func pairingFields(_ fingerprint: String) -> some View {
        LabeledContent("Device key SHA-256") { Text(fingerprint).monospaced().textSelection(.enabled) }
        Toggle("I verified the server ID with my operator", isOn: $connection.verifiedServer)
        TextField("Approval ID", text: $connection.approval).autocorrectionDisabled()
        SecureField("One-time pairing code", text: $connection.pairingCode).onSubmit(pairAction)
        Button("Pair", action: pairAction)
            .disabled(!connection.verifiedServer || connection.approval.isEmpty || connection.pairingCode.isEmpty)
    }
}
