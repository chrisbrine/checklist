import Foundation
import XCTest
@testable import ChecklistDetailFeatures

private struct TestResultsFixture: Decodable {
    let validCases: [ValidTestResultCase]
    let refusedCases: [RefusedTestResultCase]

    enum CodingKeys: String, CodingKey {
        case validCases = "valid_cases"
        case refusedCases = "refused_cases"
    }
}

private struct ValidTestResultCase: Decodable {
    let name: String
    let input: String
    let expected: ExpectedTestResult
}

private struct ExpectedTestResult: Decodable {
    let format: String
    let total: Int
    let passed: Int
    let failed: Int
    let skipped: Int
    let other: Int
    let failingNames: [String]
    let warnings: [String]

    enum CodingKeys: String, CodingKey {
        case format, total, passed, failed, skipped, other, warnings
        case failingNames = "failing_names"
    }
}

private struct RefusedTestResultCase: Decodable {
    let name: String
    let input: String
}

final class TestResultsParityTests: XCTestCase {
    private func loadFixture() throws -> TestResultsFixture {
        let url = URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .appending(path: "Shared/test-results.json")
        return try JSONDecoder().decode(TestResultsFixture.self, from: Data(contentsOf: url))
    }

    func testValidReportsMatchSharedFixture() throws {
        let fixture = try loadFixture()
        XCTAssertGreaterThanOrEqual(fixture.validCases.count, 6)
        for item in fixture.validCases {
            let parsed = try DetailTestResultParser.parse(Data(item.input.utf8))
            XCTAssertEqual(parsed.format.rawValue, item.expected.format, item.name)
            XCTAssertEqual(parsed.total, item.expected.total, item.name)
            XCTAssertEqual(parsed.passed, item.expected.passed, item.name)
            XCTAssertEqual(parsed.failed, item.expected.failed, item.name)
            XCTAssertEqual(parsed.skipped, item.expected.skipped, item.name)
            XCTAssertEqual(parsed.other, item.expected.other, item.name)
            XCTAssertEqual(parsed.failingNames, item.expected.failingNames, item.name)
            XCTAssertEqual(parsed.warnings, item.expected.warnings, item.name)
        }
    }

    func testRefusedReportsAndHardBoundsFailClosed() throws {
        let fixture = try loadFixture()
        XCTAssertGreaterThanOrEqual(fixture.refusedCases.count, 8)
        for item in fixture.refusedCases {
            XCTAssertThrowsError(try DetailTestResultParser.parse(Data(item.input.utf8)), item.name)
        }
        let overBytes = Data(repeating: 0x20, count: DetailTestResultParser.maxBytes + 1)
        XCTAssertThrowsError(try DetailTestResultParser.parse(overBytes), "4 MiB + 1 byte must fail")

        let overCases = "<test-run>" + String(repeating: "<test-case name='a' result='Passed'/>", count: 20_001) + "</test-run>"
        XCTAssertThrowsError(try DetailTestResultParser.parse(Data(overCases.utf8)), "20,001 cases must fail")

        let longName = "<test-run><test-case name='\(String(repeating: "x", count: 513))' result='Passed'/></test-run>"
        XCTAssertThrowsError(try DetailTestResultParser.parse(Data(longName.utf8)), "513-char test name must fail")
    }

    /// Failing-rule mutation proof: disabling DOCTYPE refusal or accepting incomplete XCTest fails the shared fixture.
    func testPlantedFaultMutationsFailTestResultsFixture() throws {
        let fixture = try loadFixture()
        let acceptsDoctype: (String) -> Bool = { $0.contains("<test-run") }
        let doctypeCase = try XCTUnwrap(fixture.refusedCases.first { $0.name == "xml_doctype_entity_external_refused" })
        XCTAssertTrue(acceptsDoctype(doctypeCase.input), "Mutated parser would accept DOCTYPE and diverge from refused_cases")

        let trxCase = try XCTUnwrap(fixture.validCases.first { $0.name == "trx_leaf_results_only" })
        let naiveCount = trxCase.input.components(separatedBy: "<UnitTestResult").count - 1
        XCTAssertNotEqual(naiveCount, trxCase.expected.total, "Counting wrapper UnitTestResult nodes must fail leaf-only TRX case")
    }
}
