import ChecklistTransport
import SwiftUI

struct ConnectionView: View {
    @Bindable var connection: ConnectionModel

    var body: some View {
        Form {
            Section("Server") {
                TextField("HTTPS origin", text: $connection.originText)
                    .textContentType(.URL)
                    .autocorrectionDisabled()
                    .onSubmit { Task { await connection.connect() } }
                Button("Connect") { Task { await connection.connect() } }
                    .disabled(!connection.credentialsEnabled)
                LabeledContent("Status", value: connection.status)
                    .accessibilityIdentifier("connection-status")
            }
            if let identity = connection.identity {
                installation(identity)
            }
            authentication
        }
        .formStyle(.grouped)
        .disabled(connection.busy)
        .navigationTitle("Connection")
    }

    private func installation(_ identity: ServiceIdentity) -> some View {
        Section("Installation") {
            LabeledContent("Server ID", value: identity.serverID)
            if connection.canReplace { LabeledContent("Incarnation", value: identity.incarnation) }
            LabeledContent("Version", value: identity.version)
            if !identity.capabilities.isEmpty {
                LabeledContent("Capabilities", value: identity.capabilities.joined(separator: ", "))
            }
            if connection.streamStatus == .current || connection.orchestrator != nil {
                LabeledContent("Orchestrator", value: connection.orchestrator?.title ?? "No designation")
            }
            if connection.streamStatus == .current {
                Button("Refresh") { Task { await connection.refreshDesignation() } }
            }
            if connection.pendingCount > 0 {
                LabeledContent("Pending command receipts", value: String(connection.pendingCount))
            }
        }
        .textSelection(.enabled)
    }

    @ViewBuilder
    private var authentication: some View {
        if connection.canReplace {
            replacement
        } else if connection.bound, connection.streamStatus != .current {
            Section("Device") {
                Button(connection.refreshAvailable ? "Unlock connection" : "Authenticate device") {
                    Task { await connection.unlock() }
                }
            }
        } else if !connection.bound, connection.identity != nil {
            pairing
        }
    }

    private var replacement: some View {
        Section("Installation changed") {
            Button("Show replacement identity") { Task { await connection.loadReplacementIdentity() } }
            if connection.identity != nil {
                Toggle("I verified the replacement with my operator", isOn: $connection.verifiedServer)
                Button("Pair with replacement") { Task { await connection.acceptReplacement() } }
                    .disabled(!connection.verifiedServer)
            }
        }
    }

    private var pairing: some View {
        Section("Pair this Mac") {
            if let fingerprint = connection.fingerprint {
                LabeledContent("Device key SHA-256") {
                    Text(fingerprint).monospaced().textSelection(.enabled)
                }
                Toggle("I verified the server ID with my operator", isOn: $connection.verifiedServer)
                TextField("Approval ID", text: $connection.approval).autocorrectionDisabled()
                SecureField("One-time pairing code", text: $connection.pairingCode)
                    .onSubmit { Task { await connection.pair() } }
                Button("Pair") { Task { await connection.pair() } }
                    .disabled(!connection.verifiedServer || connection.approval.isEmpty || connection.pairingCode.isEmpty)
            } else {
                Button("Show device fingerprint") { Task { await connection.preparePairing() } }
            }
        }
    }
}
