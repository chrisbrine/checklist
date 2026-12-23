import ChecklistOwner
import Foundation

enum MediaRoundPresentation: Equatable {
    case cards, comparison

    static let takeFields = ["character", "animation_label", "direction", "take"]

    init(schema: WatchValue) {
        let layout = schema["layout"]
        if layout["kind"].string == "video_compare", layout["loop"].bool == true,
           Set(Self.columns(schema)).isSuperset(of: ["character", "animation_label", "direction"]) {
            self = .cards
        } else {
            self = .comparison
        }
    }

    static func columns(_ schema: WatchValue) -> [String] {
        let fields = Set(schema["fields"].array.compactMap { $0["id"].string })
        return takeFields.filter(fields.contains)
    }
}

enum MediaTakeTitle {
    static func make(_ row: MediaRow) -> String { MediaTakeLabel.text(row.record["metadata"]) ?? row.title }
}

struct MediaRoundAccess {
    var refresh: UUID?
    var historyOnly = false

    var allowsWrites: Bool { !historyOnly }

    func allows(_ sheet: MediaRoundSheet) -> Bool { allowsWrites || sheet == .group }
}

enum MediaRoundSheet: String, Identifiable {
    case item, link, intake, publication, bulk, cancel, close, group, archive, send, rework, successor, delete

    var id: String { rawValue }
}
