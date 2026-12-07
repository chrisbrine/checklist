import Foundation

extension ChecklistClient {
    package func inspectMachineApprovalCommand(_ id: String, enrollment: Bool = true, matching intent: OwnerIntent? = nil) async throws -> CommandReceipt? {
        guard id.isWireUUID else { throw ClientError.invalidRequest }
        if let intent { try requireOriginalIntent(id, matches: intent) }
        try await verifyCurrentAuthority()
        let stamp = authorityStamp
        let reply = try await http.exchange(http.request("GET", ["v1", "commands", id], token: token()))
        try checkStamp(stamp)
        if reply.isAuthoritativeCommandAbsence { return nil }
        return try CommandReceipt(reply: reply, id: id, enrollment: enrollment)
    }

    package func checkMachineApprovalInstallation(_ installation: OwnerInstallation) throws -> InstallationScope {
        let scope = try currentScope()
        guard installation.matches(scope) else { throw ClientError.identityChanged }
        return scope
    }

}
