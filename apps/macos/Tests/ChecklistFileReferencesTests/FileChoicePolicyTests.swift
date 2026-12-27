import ChecklistFileReferences
import XCTest

final class FileChoicePolicyTests: XCTestCase {
    func testFileQuestionOffersBothCopyAndKeepOnMacByDefault() {
        let policy = FileChoicePolicy(questionKind: "file", existingMode: nil, allowsLocalReference: true)
        XCTAssertFalse(policy.choosesDirectoriesOnly)
        XCTAssertTrue(policy.canSendCopy)
        XCTAssertTrue(policy.canKeepOnMac)
        XCTAssertEqual(policy.defaultMode, .copy)
        XCTAssertNil(policy.restrictionNote)
    }

    func testDirectoryQuestionAllowsLocalReferenceOnly() {
        let policy = FileChoicePolicy(questionKind: "directory", existingMode: nil, allowsLocalReference: true)
        XCTAssertTrue(policy.choosesDirectoriesOnly)
        XCTAssertFalse(policy.canSendCopy)
        XCTAssertTrue(policy.canKeepOnMac)
        XCTAssertEqual(policy.defaultMode, .localReference)
        XCTAssertTrue(policy.restrictionNote?.contains("Folders stay on this Mac") == true)
    }

    func testExistingModeEnforcesMutualExclusivityInFinderPanel() {
        let afterCopy = FileChoicePolicy(questionKind: "file", existingMode: .copy, allowsLocalReference: true)
        XCTAssertTrue(afterCopy.canSendCopy)
        XCTAssertFalse(afterCopy.canKeepOnMac)
        XCTAssertEqual(afterCopy.defaultMode, .copy)

        let afterRef = FileChoicePolicy(questionKind: "file", existingMode: .localReference, allowsLocalReference: true)
        XCTAssertFalse(afterRef.canSendCopy)
        XCTAssertTrue(afterRef.canKeepOnMac)
        XCTAssertEqual(afterRef.defaultMode, .localReference)
    }

    func testEitherQuestionMatchesServerFileOnlyContract() {
        let policy = FileChoicePolicy(questionKind: "either", existingMode: nil, allowsLocalReference: true)
        XCTAssertFalse(policy.choosesDirectoriesOnly)
        XCTAssertFalse(policy.canChooseDirectories)
        XCTAssertTrue(policy.canSendCopy)
        XCTAssertTrue(policy.canKeepOnMac)
    }
}
