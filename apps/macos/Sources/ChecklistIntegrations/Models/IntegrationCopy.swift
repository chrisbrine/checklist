import Foundation

/// Exact local date/time formatting mandated by the UI/UX spec (§6.1 #5: exact local times, never relative).
public enum IntegrationDateFormat {
    public static func timestamp(
        _ date: Date,
        timeZone: TimeZone = .autoupdatingCurrent,
        locale: Locale = Locale(identifier: "en_US_POSIX")
    ) -> String {
        "\(shortDayMonth(date, timeZone: timeZone, locale: locale)) at \(shortTime(date, timeZone: timeZone, locale: locale))"
    }

    public static func shortDayMonth(
        _ date: Date,
        timeZone: TimeZone = .autoupdatingCurrent,
        locale: Locale = Locale(identifier: "en_US_POSIX")
    ) -> String {
        format(date, pattern: "d MMM", timeZone: timeZone, locale: locale)
    }

    public static func shortTime(
        _ date: Date,
        timeZone: TimeZone = .autoupdatingCurrent,
        locale: Locale = Locale(identifier: "en_US_POSIX")
    ) -> String {
        format(date, pattern: "h:mm a", timeZone: timeZone, locale: locale)
    }

    public static func isExpiringSoon(_ expiresAt: Date?, now: Date = Date(), withinDays: Int = 14) -> Bool {
        guard let expiresAt else { return false }
        let threshold = now.addingTimeInterval(TimeInterval(withinDays) * 86_400)
        return expiresAt > now && expiresAt <= threshold
    }

    private static func format(_ date: Date, pattern: String, timeZone: TimeZone, locale: Locale) -> String {
        let formatter = DateFormatter()
        formatter.locale = locale; formatter.timeZone = timeZone; formatter.dateFormat = pattern
        return formatter.string(from: date)
    }
}

/// Plain-English copy for check runs, previews, links, accounts and confirmations (§2, §3, §6).
public enum IntegrationCopy {
    public static func emptyStateDescription(providers: [IntegrationProviderManifest]) -> String {
        let names = providers.filter(\.enabled).map(\.displayName)
        guard !names.isEmpty else { return "Connect an external tracker to turn new issues into Draft tickets." }
        let joined: String
        switch names.count {
        case 1: joined = names[0]
        case 2: joined = "\(names[0]) or \(names[1])"
        default: joined = names.dropLast().joined(separator: ", ") + " or " + (names.last ?? "")
        }
        return "Connect \(joined) to turn new issues into Draft tickets."
    }

    public static func checkSummary(counts: CheckRunCounts, runFailed: Bool = false) -> String {
        var parts: [String] = []
        if counts.newCount > 0 { parts.append("\(counts.newCount) new \(counts.newCount == 1 ? "ticket" : "tickets")") }
        if counts.carriedOverCount > 0 { parts.append("\(counts.carriedOverCount) left for the next check") }
        if counts.failedCount > 0 { parts.append("\(counts.failedCount) \(counts.failedCount == 1 ? "link" : "links") failed") }
        if parts.isEmpty { return runFailed ? "This check failed. The next check tries again." : "Nothing new" }
        return parts.joined(separator: ", ")
    }

    public static func lastCheckLine(_ run: IntegrationCheckRun, timeZone: TimeZone = .autoupdatingCurrent) -> String {
        let summary = checkSummary(counts: run.counts, runFailed: run.state == .failed)
        guard let stamp = run.finishedAt ?? run.startedAt else { return summary }
        return "\(IntegrationDateFormat.timestamp(stamp, timeZone: timeZone)) · \(summary)"
    }

    public static func activeCheckText(_ run: IntegrationCheckRun) -> String {
        switch run.state {
        case .queued: return "Check starts soon"
        case .waiting: return waitReasonText(run.waitReason)
        case .running: return runningCheckText(run)
        default: return checkSummary(counts: run.counts, runFailed: run.state == .failed)
        }
    }

    private static func runningCheckText(_ run: IntegrationCheckRun) -> String {
        if let scope = run.currentScope, !scope.isEmpty, run.linksTotal > 0 {
            return "Checking \(scope) · \(min(run.linksDone + 1, run.linksTotal)) of \(run.linksTotal)"
        }
        if run.linksTotal > 0 { return "Checking · \(run.linksDone) of \(run.linksTotal)" }
        return "Checking…"
    }

    public static func waitReasonText(_ reason: CheckRunWaitReason?) -> String {
        switch reason {
        case .backupCapture: "Waiting for a backup to finish"
        case .writeAdmissionClosed: "Waiting for server maintenance to finish"
        case .quiescence: "Waiting for the server to settle"
        case .unknown, .none: "Waiting to start the check"
        }
    }

    public static func linkLastResultText(
        _ link: IntegrationLink,
        accountFailed: Bool,
        context: ReasonMessageContext
    ) -> String {
        if link.state == .pausedRestore { return "Paused after a restore." }
        if link.state == .noAccount || accountFailed { return "Waiting for the account" }
        if let code = linkFailureCode(link) {
            var enriched = context
            enriched.retryAfterAt = link.lastResult?.retryAfterAt
            return reasonMessage(code, context: enriched)
        }
        if link.healthState == .needsAttention || (link.lastResult?.failedCount ?? 0) > 0 {
            return "This check failed. The next check tries again."
        }
        guard let result = link.lastResult else { return "Not checked yet" }
        return healthyLinkCountsText(result)
    }

    private static func linkFailureCode(_ link: IntegrationLink) -> IntegrationReasonCode? {
        if link.healthState == .needsAttention { return link.lastErrorCode ?? link.lastResult?.reasonCode }
        guard let result = link.lastResult, result.failedCount > 0 else { return nil }
        return result.reasonCode ?? link.lastErrorCode
    }

    private static func healthyLinkCountsText(_ result: LinkLastResult) -> String {
        var parts: [String] = []
        if result.newCount > 0 { parts.append("\(result.newCount) new \(result.newCount == 1 ? "ticket" : "tickets")") }
        if result.carriedOverCount > 0 { parts.append("\(result.carriedOverCount) left for the next check") }
        return parts.isEmpty ? "Nothing new" : parts.joined(separator: " · ")
    }

    public static func previewText(_ preview: IntegrationLinkPreview, startMode: StartMode, itemNoun: DisplayNoun) -> String {
        let countText = preview.matchingCount.formatted(.number)
        let noun = itemNoun.form(for: preview.matchingCount)
        if startMode == .onlyNew {
            return preview.matchingCount == 0 ? "Creates no tickets now." : "Creates no tickets now. \(countText) open \(noun) are left out."
        }
        if preview.isLowerBound { return "Creates more than \(countText) Draft tickets." }
        if preview.matchingCount == 0 { return "No open \(itemNoun.plural) to import right now." }
        let word = preview.matchingCount == 1 ? "Draft ticket" : "Draft tickets"
        if preview.matchingCount > preview.perRunCap {
            return "Creates \(countText) \(word). The first check takes \(preview.perRunCap), the rest follow in later checks."
        }
        return "Creates \(countText) \(word)."
    }

    public static func disconnectMessage(linkCount: Int, pendingActionCount: Int) -> String {
        var parts: [String] = []
        if linkCount > 0 {
            parts.append("Checks and updates stop for \(linkCount == 1 ? "1 link" : "\(linkCount) links").")
        }
        parts.append("Your tickets and their history stay.")
        if pendingActionCount > 0 {
            let word = pendingActionCount == 1 ? "1 update that is" : "\(pendingActionCount) updates that are"
            parts.append("\(word) still waiting will not be sent.")
        }
        return parts.joined(separator: " ")
    }

    public static func removeLinkMessage(itemPlural: String) -> String {
        "Checklist stops importing its \(itemPlural) and stops updating them. Tickets and history stay."
    }

    public static func tokenInVaultWarning(tokenMethodLabel: String = "Token") -> String {
        "That looks like a token, not a name. Use the \(tokenMethodLabel) tab."
    }

    public static func intervalLabel(hours: Int?) -> String {
        guard let hours else { return "Off" }
        switch hours {
        case 24: return "24 hours"
        case 48: return "48 hours (default)"
        case 72: return "72 hours"
        case 168: return "7 days"
        default: return "\(hours) hours"
        }
    }
}
