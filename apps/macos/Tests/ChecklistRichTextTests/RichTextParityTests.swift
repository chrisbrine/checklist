import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistDetailFeatures

private struct RichTextFixture: Decodable {
    let markdownBlocks: [MarkdownCase]
    let inlineLinks: [LinkCase]
    let inertInline: [InertCase]
    let richEnvelopes: [EnvelopeCase]
    let tables: [TableCase]
    let charts: [ChartCase]
    let htmlBlocks: [HTMLCase]

    enum CodingKeys: String, CodingKey {
        case markdownBlocks = "markdown_blocks"
        case inlineLinks = "inline_links"
        case inertInline = "inert_inline"
        case richEnvelopes = "rich_envelopes"
        case tables, charts
        case htmlBlocks = "html_blocks"
    }
}

private struct MarkdownCase: Decodable {
    let name: String
    let text: String
    let expected: [ExpectedMarkdown]
}

private struct ExpectedMarkdown: Decodable, Equatable {
    let type: String
    let text: String?
    let language: String?
    let source: String?
}

private struct LinkCase: Decodable { let name: String; let url: String; let allowed: Bool }
private struct InertCase: Decodable { let name: String; let text: String }
private struct EnvelopeCase: Decodable {
    let name: String; let text: String; let envelope: WatchValue; let expectedBlockCount: Int
    enum CodingKeys: String, CodingKey { case name, text, envelope; case expectedBlockCount = "expected_block_count" }
}
private struct TableCase: Decodable {
    let name: String; let block: WatchValue; let valid: Bool; let headers: [String]?; let rowCount: Int?
    enum CodingKeys: String, CodingKey { case name, block, valid, headers; case rowCount = "row_count" }
}
private struct ChartCase: Decodable {
    let name: String; let block: WatchValue; let valid: Bool; let kind: String?; let pointCount: Int?; let x: String?; let y: String?
    enum CodingKeys: String, CodingKey { case name, block, valid, kind, x, y; case pointCount = "point_count" }
}
private struct HTMLCase: Decodable {
    let name: String; let markup: String; let css: String; let valid: Bool
    let blockKinds: [String]?; let firstRunTexts: [String]?
    enum CodingKeys: String, CodingKey {
        case name, markup, css, valid
        case blockKinds = "block_kinds"; case firstRunTexts = "first_run_texts"
    }
}

final class RichTextParityTests: XCTestCase {
    private func loadFixture() throws -> RichTextFixture {
        let url = URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .appending(path: "Shared/rich-text.json")
        return try JSONDecoder().decode(RichTextFixture.self, from: Data(contentsOf: url))
    }

    private func encodeBlock(_ block: DetailMarkdownBlock) -> ExpectedMarkdown {
        switch block {
        case .title(let t): .init(type: "heading", text: t, language: nil, source: nil)
        case .quote(let t): .init(type: "quote", text: t, language: nil, source: nil)
        case .list(let t): .init(type: "list", text: t, language: nil, source: nil)
        case .code(let lang, let src): .init(type: "code", text: nil, language: lang, source: src)
        case .paragraph(let t): .init(type: "paragraph", text: t, language: nil, source: nil)
        }
    }

    private func kindName(_ kind: DetailHTMLBlockKind) -> String {
        switch kind {
        case .text: "text"
        case .heading: "heading"
        case .quote: "quote"
        case .bullet: "bullet"
        case .code: "code"
        case .rule: "rule"
        }
    }

    func testMarkdownBlocksMatchSharedFixture() throws {
        let fixture = try loadFixture()
        for item in fixture.markdownBlocks {
            let parsed = DetailMarkdownBlock.parse(item.text).map(encodeBlock)
            XCTAssertEqual(parsed, item.expected, item.name)
        }
    }

    @MainActor func testInlineLinksAndInertMarkupMatchSharedFixture() throws {
        let fixture = try loadFixture()
        for item in fixture.inlineLinks {
            let parsed = URL(string: item.url)
            let allowed = parsed.map(DetailInline.allowed) ?? false
            XCTAssertEqual(allowed, item.allowed, item.name)
        }
        for item in fixture.inertInline {
            XCTAssertEqual(String(DetailInline.rendered(item.text).characters), item.text, item.name)
        }
    }

    func testRichEnvelopesAndBoundsMatchSharedFixture() throws {
        let fixture = try loadFixture()
        for item in fixture.richEnvelopes {
            let parsed = DetailRichContent(item.envelope, text: item.text, digest: nil)
            XCTAssertEqual(parsed.blocks.count, item.expectedBlockCount, item.name)
        }
        let blocks = (0..<33).map { idx in
            WatchValue.object(["block_id": .string("b\(idx)"), "type": .string("markdown"), "fallback": .string("line \(idx)")])
        }
        let text = (0..<33).map { "line \($0)" }.joined(separator: "\n\n")
        let over = WatchValue.object(["schema_version": .integer(1), "blocks": .array(blocks)])
        XCTAssertTrue(DetailRichContent(over, text: text, digest: nil).blocks.isEmpty)
    }

    func testTablesAndChartsMatchSharedFixtureAndBounds() throws {
        let fixture = try loadFixture()
        for item in fixture.tables {
            let parsed = DetailTableData(item.block)
            XCTAssertEqual(parsed != nil, item.valid, item.name)
            if let parsed {
                XCTAssertEqual(parsed.headers, item.headers, item.name)
                XCTAssertEqual(parsed.rows.count, item.rowCount, item.name)
            }
        }
        for item in fixture.charts {
            let parsed = DetailChartData(item.block)
            XCTAssertEqual(parsed != nil, item.valid, item.name)
            if let parsed {
                XCTAssertEqual(parsed.kind.rawValue, item.kind, item.name)
                XCTAssertEqual(parsed.points.count, item.pointCount, item.name)
                XCTAssertEqual(parsed.x, item.x, item.name)
                XCTAssertEqual(parsed.y, item.y, item.name)
            }
        }
    }

    func testHTMLBlocksAnd2001ElementLimitMatchSharedFixture() throws {
        let fixture = try loadFixture()
        for item in fixture.htmlBlocks {
            let doc = DetailHTMLDocument(markup: item.markup, css: item.css)
            XCTAssertEqual(doc != nil, item.valid, item.name)
            if let doc, let kinds = item.blockKinds {
                XCTAssertEqual(doc.blocks.map { kindName($0.kind) }, kinds, item.name)
            }
            if let doc, let firstRuns = item.firstRunTexts {
                XCTAssertEqual(doc.blocks.compactMap { $0.runs.first?.text }, firstRuns, item.name)
            }
        }
        let tooMany = String(repeating: "<span>x</span>", count: 2_001)
        XCTAssertNil(DetailHTMLDocument(markup: tooMany, css: ""))
        let oversized = "<p>" + String(repeating: "a", count: 65_540) + "</p>"
        XCTAssertNil(DetailHTMLDocument(markup: oversized, css: ""))
    }

    /// Failing-rule mutation proof: relaxing any shared security/bounds rule must fail the shared fixture.
    func testPlantedFaultMutationsFailSharedRichTextFixture() throws {
        let fixture = try loadFixture()
        let brokenLinkCheck: (String) -> Bool = { $0.hasPrefix("http") }
        let linkMismatches = fixture.inlineLinks.filter { brokenLinkCheck($0.url) != $0.allowed }
        XCTAssertFalse(linkMismatches.isEmpty, "Allowing http:// must fail inline_links fixture")

        let brokenTableCheck: (WatchValue) -> Bool = { !$0["columns"].array.isEmpty }
        let tableMismatches = fixture.tables.filter { brokenTableCheck($0.block) != $0.valid }
        XCTAssertFalse(tableMismatches.isEmpty, "Skipping cell type validation must fail tables fixture")

        let brokenHtmlCheck: (String) -> Bool = { !$0.contains("<script") }
        let htmlMismatches = fixture.htmlBlocks.filter { brokenHtmlCheck($0.markup) != $0.valid }
        XCTAssertFalse(htmlMismatches.isEmpty, "Ignoring DOCTYPE/CSS/onclick checks must fail html_blocks fixture")
    }
}
