import XCTest
@testable import ChecklistApp

final class StorageSettingsSummaryTests: XCTestCase {
    func testCapacityAttentionAndAutomaticFailureShowActionAndRetryTime() {
        XCTAssertEqual(StorageSettingsSummary.backupAttentionTitle(["reason": "snapshot_free_space"]), "Backup needs more free space")
        XCTAssertEqual(StorageSettingsSummary.backupAttentionTitle(["reason": "snapshot_deadline"]), "Backup ran out of time")
        let rows = StorageSettingsSummary.automaticBackup(["state": "failed", "next_step": "Free space on the backup volume.", "retry_not_before": "2026-01-01T15:00:00Z"])
        XCTAssertEqual(rows.map(\.value), ["Failed", "Free space on the backup volume.", "2026-01-01T15:00:00Z"])
        XCTAssertEqual(StorageSettingsSummary.automaticBackup(["state": "complete"]).map(\.value), ["Verified"])
    }
    func testMissingManagedFileAttentionNamesProjectTicketAndFile() {
        let attempt: [String:Any] = [
            "state":"failed","reason":"file_missing","family":"source_capture",
            "project_name":"Test project","ticket_key":"T-2",
            "relative_path":"source-captures/project-identifier/capture/source/readme.md",
        ]
        let title = "Backup blocked by a missing managed file · Test project · T-2 · readme.md"
        XCTAssertEqual(StorageSettingsSummary.backupAttentionTitle(attempt),title)
        XCTAssertEqual(StorageSettingsSummary.automaticBackup(attempt).first { $0.label == "Failure" }?.value,title)
    }
    func testPreviewShowsSourceCaptureTimeAndVerificationTime() {
        let rows = StorageSettingsSummary.preview(["path":"/backup","source_root":"/source-installation","store_id":"store-id","captured_at":"2026-10-23T12:34:56Z","verified_at":"2026-10-24T01:02:03Z"])
        XCTAssertEqual(rows.first {$0.label == "Source installation"}?.value,"/source-installation")
        XCTAssertEqual(rows.first {$0.label == "Captured"}?.value,"2026-10-23T12:34:56Z")
        XCTAssertEqual(rows.first {$0.label == "Verified now"}?.value,"2026-10-24T01:02:03Z")
        XCTAssertEqual(StorageSettingsSummary.preview([:]).first {$0.label == "Captured"}?.value,"Not recorded")
    }
    func testStorageSummaryKeepsLogicalAllocationAndUnknownReclamationDistinct() {
        let rows = StorageSettingsSummary.retained(["observed_copy_count":2,"unmeasured_backup_count":3,"logical_bytes_at_verification":4096,"allocated_file_bytes_at_verification":8192])
        XCTAssertEqual(rows.first {$0.label == "Measured copies"}?.value,"2")
        XCTAssertEqual(rows.first {$0.label == "Older backups without measurements"}?.value,"3")
        XCTAssertEqual(rows.first {$0.label == "Recorded logical file lengths"}?.value,StorageSettingsSummary.bytes(4096))
        XCTAssertEqual(rows.first {$0.label == "Recorded allocated file blocks"}?.value,StorageSettingsSummary.bytes(8192))
        XCTAssertEqual(rows.first {$0.label == "Exclusive physical storage"}?.value,"Not measured")
        XCTAssertEqual(rows.first {$0.label == "Space reclaimable by deletion"}?.value,"Not measured")
        XCTAssertEqual(StorageSettingsSummary.retained([:]).first {$0.label == "Recorded logical file lengths"}?.value,"Not measured")
    }
    func testLastVerificationShowsReceiptTimeAndPreservesMissingMeasurement() {
        let rows = StorageSettingsSummary.observation(["verified_at":"2026-10-23T12:34:56Z","path":"/last-verified-copy"])
        XCTAssertEqual(rows.first {$0.label == "Verified"}?.value,"2026-10-23T12:34:56Z")
        XCTAssertEqual(rows.first {$0.label == "Copy"}?.value,"/last-verified-copy")
        XCTAssertEqual(rows.first {$0.label == "Logical file lengths"}?.value,"Not measured")
        XCTAssertEqual(StorageSettingsSummary.observation(nil),[.init(label:"Verification",value:"None recorded")])
    }
    func testRestorePreviewListsBoundedUnavailableEntriesWithExactTotals() {
        let entries: [[String:Any]] = (0..<160_000).map {["authority":"source_capture:\($0)","reason":$0 % 4 == 0 ? "rebuildable_source_build_cache" : "evidence_cleaned"]}
        let summary = StorageSettingsSummary.unavailable(["unavailable":entries])
        XCTAssertEqual(summary.total,160_000)
        XCTAssertEqual(summary.shown.count,StorageSettingsSummary.unavailableShown)
        XCTAssertEqual(summary.shown.first,.init(id:"0:source_capture:0",label:"source_capture:0",value:"rebuildable source build cache"))
        XCTAssertEqual(Set(summary.shown.map(\.id)).count,summary.shown.count)
        XCTAssertEqual(summary.reasons,[.init(id:"evidence_cleaned",label:"Evidence Cleaned",value:"120000"),.init(id:"rebuildable_source_build_cache",label:"Rebuildable Source Build Cache",value:"40000")])
        XCTAssertEqual(StorageSettingsSummary.unavailable([:]),.init(total:0,reasons:[],shown:[]))
    }
    func testRestorePreviewFamiliesOmitEmptyFamiliesAndKeepUniqueKeys() {
        let rows = StorageSettingsSummary.recordFamilies(["record_families":["task":3,"cleanup_job":0,"media_item":2,"media item":1]])
        XCTAssertEqual(rows.map(\.id),["media item","media_item","task"])
        XCTAssertEqual(rows.map(\.label),["Media Item","Media Item","Ticket"])
        XCTAssertEqual(rows.map(\.value),["1","2","3"])
    }
}
