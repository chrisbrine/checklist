import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import Foundation
import SwiftUI

public struct DetailAttachmentMetadata: View {
    let record: WatchValue
    let ticket: WatchID?

    public init(record: WatchValue, ticket: WatchID? = nil) {
        self.record = record
        self.ticket = ticket
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            if let title = workspaceReferenceLabel {
                Label(title, systemImage: "link").checklistFont(.caption)
            }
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

    var workspaceReferenceLabel: String? {
        guard let ticket, DetailAttachmentLink(record, ticket: ticket) != nil,
              record["mode"].string == "external_reference", record["availability"].string == "available",
              record["unlinked"].bool != true else { return nil }
        let reference = record["local_reference"]
        guard (reference["workspace_revision"].integer ?? 0) > 0,
              reference["local_ref"].string.flatMap(UUID.init(uuidString:)) != nil,
              reference["root_ref"].string.flatMap(UUID.init(uuidString:)) != nil,
              reference["machine_id"].string?.isEmpty == false else { return nil }
        return switch reference["kind"].string {
        case "file": "Local file reference"
        case "directory": "Local folder reference"
        default: nil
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
