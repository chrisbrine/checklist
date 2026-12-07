import ChecklistOwner
import ChecklistStyle
import SwiftUI

public struct DetailAttachmentMetadata: View {
    let record: WatchValue

    public init(record: WatchValue) { self.record = record }

    public var body: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            if let message = unavailableLabel {
                Label(message, systemImage: "exclamationmark.triangle")
                    .checklistFont(.caption)
                    .foregroundStyle(Color.checklistSecondaryText)
            }
            if let description = record["description"].string, !description.isEmpty {
                DetailText(plain: description, role: .caption)
            }
            DisclosureGroup("File details") {
                facts(record, fields: ["name", "mode", "availability", "mime_type", "size", "source_machine",
                                      "object_version", "sha256", "revision", "keep_original", "unlinked", "cleaned_at"])
            }
            .checklistFont(.caption)
        }
    }

    var unavailableLabel: String? {
        if record["unlinked"].bool == true { return "Attachment link removed" }
        if ["cleaned", "original_cleaned", "cleanup_complete"].contains(record["availability"].string ?? ""),
           record["preview_available"].bool == true { return "Original cleaned · preview retained" }
        return switch record["availability"].string {
        case "original_cleanup_pending": "Original cleanup pending"
        case "cleaned", "original_cleaned", "cleanup_complete": "Original removed by storage cleanup"
        case "missing", "unavailable", "original_missing": "Original unavailable"
        case "external_unavailable", "source_missing": "File unavailable on its source machine"
        default: nil
        }
    }
}
