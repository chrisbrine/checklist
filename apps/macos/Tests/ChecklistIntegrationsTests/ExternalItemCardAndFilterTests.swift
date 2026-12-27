import Foundation
import XCTest
@testable import ChecklistIntegrations

final class ExternalItemCardAndFilterTests: XCTestCase {
    func testCardOrdersImportedFirstKeepsFailedVisibleAndDetectsDifferingObservedTimes() {
        let baseDate = IntegrationTestFixtures.fixedDate()
        var imported = ExternalItemRef(
            providerID: "github", providerName: "GitHub", category: .codeHost,
            externalKey: "acme/sudoku#123", url: "https://github.com/acme/sudoku/issues/123"
        )
        imported.relation = .imported
        imported.observedAt = baseDate.addingTimeInterval(-3600)

        var items: [ExternalItemRef] = [imported]
        for idx in 1...7 {
            var linked = ExternalItemRef(
                providerID: "example_tracker", providerName: "Example Tracker", category: .issueTracker,
                externalKey: "EX-\(idx)", url: "https://tracker.example.test/EX-\(idx)"
            )
            linked.relation = .linked
            linked.observedAt = baseDate.addingTimeInterval(TimeInterval(-idx * 60))
            if idx == 6 {
                linked.lastReceipt = ExternalActionReceipt(
                    state: .failed,
                    text: "External update failed (credential_rejected)",
                    at: baseDate,
                    reasonCode: .credentialRejected
                )
            }
            items.append(linked)
        }

        let ordered = ExternalItemCardLogic.ordered(items)
        XCTAssertEqual(ordered.first?.externalKey, "acme/sudoku#123")
        XCTAssertFalse(ExternalItemCardLogic.hasUniformObservedTime(ordered, timeZone: IntegrationTestFixtures.vancouverTimeZone))

        let collapsed = ExternalItemCardLogic.visibleItems(ordered, expanded: false)
        XCTAssertEqual(collapsed.count, 4)
        XCTAssertTrue(collapsed.contains { $0.externalKey == "EX-6" })

        // Failed receipt builds plain-English copy from reasonCode instead of showing raw wire code (§E #25).
        let failedItem = collapsed.first { $0.externalKey == "EX-6" }!
        let receiptLine = ExternalItemCardLogic.receiptText(
            failedItem.lastReceipt!, providerName: failedItem.providerName, timeZone: IntegrationTestFixtures.vancouverTimeZone
        )
        XCTAssertEqual(receiptLine, "Example Tracker no longer accepts this token.")
        XCTAssertFalse(receiptLine.contains("credential_rejected"))
        XCTAssertEqual(failedItem.lastReceipt?.reasonCode?.isAccountLevel, true)
    }

    func testCardPlannedActionDeduplicationAndStrictManifestURLValidation() {
        XCTAssertEqual(
            ExternalItemCardLogic.formatPlannedAction(prefix: "On Done", text: "Closes issue as completed with a comment when Done."),
            "Closes issue as completed with a comment when Done."
        )
        XCTAssertEqual(
            ExternalItemCardLogic.formatPlannedAction(prefix: "On Done", text: "closes the issue with a comment."),
            "On Done: closes the issue with a comment."
        )

        let github = IntegrationTestFixtures.githubManifest()
        let validRef = ExternalItemRef(
            providerID: "github", providerName: "GitHub", category: .codeHost,
            externalKey: "acme/sudoku#1", url: "https://github.com/acme/sudoku/issues/1"
        )
        // Without manifest or allowedHost, URL MUST be nil (never accept arbitrary https host, §E #26).
        XCTAssertNil(validRef.validatedURL(manifest: nil))
        XCTAssertNotNil(validRef.validatedURL(manifest: github))

        let evilRef = ExternalItemRef(
            providerID: "github", providerName: "GitHub", category: .codeHost,
            externalKey: "acme/sudoku#1", url: "https://evil.example.com/acme/sudoku/issues/1"
        )
        XCTAssertNil(evilRef.validatedURL(manifest: github))
    }

    @MainActor
    func testSourceBadgeFormattingWithItemNounAndAccessibility() {
        let observed = IntegrationTestFixtures.fixedDate(year: 2026, month: 12, day: 26, hour: 16, minute: 10)
        var summary = TicketSourceSummary(
            providerName: "GitHub", category: .codeHost, shortRef: "#123",
            externalKey: "acme/sudoku#123", stateLabel: "Open"
        )
        summary.observedAt = observed; summary.moreCount = 1

        let badge = ExternalSourceBadgeView(source: summary, itemNoun: "issue", timeZone: IntegrationTestFixtures.vancouverTimeZone)
        XCTAssertEqual(badge.displayText, "GitHub #123 +1")
        XCTAssertEqual(badge.tooltipText, "GitHub acme/sudoku#123, open as of 26 Dec")
        XCTAssertEqual(badge.accessibilityText, "From GitHub, issue 123, open")

        summary.updateFailed = true
        let failedBadge = ExternalSourceBadgeView(source: summary, itemNoun: "issue", timeZone: IntegrationTestFixtures.vancouverTimeZone)
        XCTAssertEqual(failedBadge.accessibilityText, "From GitHub, issue 123, open, update failed")
    }

    func testSourceFilterFacetGatingBackwardCompatibilityAndTagHiding() {
        let emptyFacet = SourcesFacet(entries: [])
        var selection = TicketSourceFilterSelection()
        XCTAssertFalse(ExternalSourceFilterLogic.shouldShowFilter(facet: nil, selection: selection))
        XCTAssertFalse(ExternalSourceFilterLogic.shouldShowFilter(facet: emptyFacet, selection: selection))

        let facet = SourcesFacet(entries: [
            SourcesFacetEntry(id: "github", name: "GitHub", count: 8),
            SourcesFacetEntry(id: "example_tracker", name: "Example Tracker", count: 2),
        ])
        XCTAssertTrue(ExternalSourceFilterLogic.shouldShowFilter(facet: facet, selection: selection))

        selection.setSourceProvider("github"); selection.externalState = .open
        XCTAssertEqual(ExternalSourceFilterLogic.activeFilterLabel(selection: selection, facet: facet), "Source: GitHub · Open")
        XCTAssertTrue(ExternalSourceFilterLogic.wireViewFields(selection: selection, serverReturnedSourcesFacet: false).isEmpty)
        XCTAssertEqual(
            ExternalSourceFilterLogic.wireViewFields(selection: selection, serverReturnedSourcesFacet: true),
            ["source_provider": "github", "external_state": "open"]
        )
        XCTAssertEqual(ExternalSourceFilterLogic.visibleTags(["bug", "source:github", "ui"], hasStructuredSource: true), ["bug", "ui"])
    }

    func testDecodesServerExternalItemCardViewWithHostField() throws {
        // Exact Rust ExternalItemCardView wire payload (`checklist-integration-writeback/src/projection.rs`).
        let wireJSON = """
        {
          "provider_id": "gitea",
          "provider_name": "Gitea",
          "category": "code_host",
          "external_key": "fleet/checklist#42",
          "short_ref": "#42",
          "url": "https://git.nalgrove.home.arpa:3443/fleet/checklist/issues/42",
          "relation": "imported",
          "normalized_state": "open",
          "state_label": "Open",
          "observed_at": "2026-12-26T20:10:00Z",
          "visibility": "private",
          "planned": {
            "on_done_text": "Close issue as completed with a comment",
            "on_cancel_text": "Leave issue unchanged"
          },
          "host": "git.nalgrove.home.arpa:3443"
        }
        """
        let decoded = try IntegrationsJSONCodec.makeDecoder().decode(ExternalItemRef.self, from: Data(wireJSON.utf8))
        XCTAssertEqual(decoded.allowedHost, "git.nalgrove.home.arpa:3443")
        XCTAssertEqual(decoded.validatedURL(manifest: IntegrationTestFixtures.giteaManifest())?.host, "git.nalgrove.home.arpa")
        XCTAssertEqual(decoded.validatedURL(manifest: IntegrationTestFixtures.giteaManifest())?.port, 3443)
    }

    func testMultiItemOpenTicketShowsCountsBothPlannedActionsAndReceiptWhileClosedOmitsPlans() {
        let now = IntegrationTestFixtures.fixedDate()
        var sentry = ExternalItemRef(
            providerID: "sentry", providerName: "Sentry", category: .errorMonitor,
            externalKey: "API-104", url: "https://sentry.io/organizations/acme/issues/104/"
        )
        sentry.observedAt = now
        sentry.counts = ExternalItemCounts(events: 1248, users: 87, lastSeenAt: now)
        sentry.planned = ExternalItemPlannedActions(
            onDoneText: "Resolves error in Sentry",
            onCancelText: "Leaves error unresolved"
        )
        sentry.lastReceipt = ExternalActionReceipt(state: .applied, text: "Commented on Sentry", at: now)

        let openLines = ExternalItemCardLogic.rowDetailLines(
            for: sentry, ticketIsOpen: true, timeZone: IntegrationTestFixtures.vancouverTimeZone
        )
        XCTAssertEqual(openLines.count, 3)
        XCTAssertTrue(openLines[0].contains("1,248 events") && openLines[0].contains("87 users"))
        XCTAssertTrue(openLines[1].contains("On Done: Resolves error in Sentry"))
        XCTAssertTrue(openLines[2].contains("On cancel: Leaves error unresolved"))

        let closedLines = ExternalItemCardLogic.rowDetailLines(
            for: sentry, ticketIsOpen: false, timeZone: IntegrationTestFixtures.vancouverTimeZone
        )
        XCTAssertEqual(closedLines.count, 1)
        XCTAssertTrue(closedLines[0].contains("1,248 events"))
    }
}
