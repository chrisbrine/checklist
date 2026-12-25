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
    case let issue as MediaDecisionIssue: issue.message
    case WatchIssue.changed, ClientError.refused(412, _): "The target changed. Refresh and inspect the current version."
    case ClientError.refused(_, let code): refusal(code)
    default: WatchIssue(error).title
    }
}

/// What the owner reads for a code that needs its own words.
private func refusal(_ code: String?) -> String {
    switch code {
    case "MEDIA_ROUND_CLOSED": "This review round is not open, so your last press changed nothing. Refresh to see the round."
    case "MEDIA_MANIFEST_CHANGED": ownerIssue(WatchIssue.changed)
    case let code?: "Request refused · \(code)"
    case nil: "Request refused."
    }
}
