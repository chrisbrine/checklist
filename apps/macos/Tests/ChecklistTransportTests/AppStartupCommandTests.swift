import ChecklistTransport
import XCTest

final class AppStartupCommandTests: XCTestCase {
    func testOnlyExistingHeadlessCommandsSelectHeadlessStartup() {
        let ownerCommands = [
            "--prepare-cutover-owner",
            "--sign-promotion-approval",
            "--finish-owner-pairing",
            "--capture-cutover-backup",
        ]
        for command in ownerCommands {
            XCTAssertTrue(OwnerKeyPreparation.handles(command))
            XCTAssertFalse(OwnerFileStoreCheck.handles(command))
        }
        XCTAssertTrue(OwnerFileStoreCheck.handles("--file-store-self-check"))
        XCTAssertFalse(OwnerKeyPreparation.handles("--file-store-self-check"))
    }

    func testOrdinaryLaunchArgumentsSelectTheApp() {
        for argument in [nil, "", "-psn_0_123", "-serverOrigin", "--capture-cutover-backup-extra"] {
            XCTAssertFalse(OwnerKeyPreparation.handles(argument))
            XCTAssertFalse(OwnerFileStoreCheck.handles(argument))
        }
    }
}
