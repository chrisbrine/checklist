import ChecklistTransport

package enum MediaInspectionIssue: Error {
    case heldVersionMissing, inlineEvidenceMissing
}

public func ownerIssue(_ error: any Error) -> String {
    switch error {
    case ClientError.signingUnavailable: "Checklist could not sign with this Mac’s Secure Enclave key."
    case ClientError.ownerProofRefused(let reason): reason ?? "Owner proof refused"
    case ClientError.outcomeUnknown(let id): "Result pending · \(id)"
    case ClientError.invalidRequest: "Complete the selected action and check its requirements."
    case MediaInspectionIssue.heldVersionMissing: "Not checked. The server did not supply the held attachment version."
    case MediaInspectionIssue.inlineEvidenceMissing: "Not checked. The server did not supply the inline evidence for this target."
    case MediaDecisionIssue.neverArrived: "Your last decision never reached the server, and the round has changed since. Look again before you decide."
    case WatchIssue.changed, ClientError.refused(412, _): "The target changed. Refresh and inspect the current version."
    case ClientError.refused(_, let code): code.map { "Request refused · \($0)" } ?? "Request refused."
    default: WatchIssue(error).title
    }
}
