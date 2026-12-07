import Foundation
import XCTest
@testable import ChecklistDetailFeatures

final class DetailTestResultTests: XCTestCase {
    func testVerifiedReportParserKeepsNUnitNamesAndCounterDiscrepancy() throws {
        let xml = """
        <test-run total="9" failed="1">
          <test-suite><test-case fullname="Assets &amp; audio" result="Passed"/>
          <test-case fullname="Dark palette" result="Failed"/>
          <test-case fullname="Imported art" result="Skipped"/></test-suite>
        </test-run>
        """
        let result = try DetailTestResultParser.parse(Data(xml.utf8))
        XCTAssertEqual(result.format, .nunit)
        XCTAssertEqual([result.total, result.passed, result.failed, result.skipped], [3, 1, 1, 1])
        XCTAssertEqual(result.failingNames, ["Dark palette"])
        XCTAssertEqual(result.warnings.count, 1)
    }

    func testTRXCountsOnlyLeafResults() throws {
        let xml = """
        <TestRun xmlns="urn:synthetic-tests">
          <Results>
            <UnitTestResult testName="suite" outcome="Failed"><InnerResults>
              <UnitTestResult testName="one" outcome="Passed"/>
              <UnitTestResult testName="two" outcome="Failed"/>
            </InnerResults></UnitTestResult>
          </Results>
          <ResultSummary outcome="Failed"><Counters total="2" passed="1" failed="1"/></ResultSummary>
        </TestRun>
        """
        let result = try DetailTestResultParser.parse(Data(xml.utf8))
        XCTAssertEqual(result.format, .trx)
        XCTAssertEqual(result.total, 2)
        XCTAssertEqual(result.failingNames, ["two"])
        XCTAssertTrue(result.warnings.isEmpty)
    }

    func testXCTestReportsFailedSuiteEvenWhenEveryCasePassed() throws {
        let input = """
        Test Suite 'All tests' started at 00:00.
        Test Case '-[RenderTests testSidebar]' passed (0.02 seconds).
        Test Suite 'All tests' failed at 00:00.
        Executed 1 test, with 1 failure (1 unexpected) in 0.02 seconds
        """
        let parsed = try DetailTestResultParser.parse(Data(input.utf8))
        XCTAssertEqual(parsed.passed, 1)
        XCTAssertEqual(parsed.failed, 0)
        XCTAssertEqual(parsed.warnings, ["Declared failed differs from the parsed cases.", "The report gives an overall outcome of failed."])
    }

    func testXCTestNeedsTheCompletedWholeRunAndXMLDisallowsExternalEntities() throws {
        let open = """
        Test Suite 'Selected tests' started at 00:00.
        Test Case '-[RenderTests testSidebar]' passed (0.02 seconds).
        """
        let close = """

        Test Suite 'Selected tests' passed at 00:00.
        Executed 1 test, with 0 failures (0 unexpected) in 0.02 seconds
        """
        XCTAssertThrowsError(try DetailTestResultParser.parse(Data(open.utf8)))
        XCTAssertEqual(try DetailTestResultParser.parse(Data((open + close).utf8)).passed, 1)
        let xml = "<!DOCTYPE test-run [<!ENTITY external SYSTEM 'file:///fixture'>]><test-run total='0'/>"
        XCTAssertThrowsError(try DetailTestResultParser.parse(Data(xml.utf8)))
    }
}
