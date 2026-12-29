import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistIntegrations

final class ExternalItemCardAndFilterTests: XCTestCase {
    func testStrictManifestURLValidation() {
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
}
