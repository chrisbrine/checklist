import ChecklistOwner
import Foundation

enum MediaRoundPresentation: Equatable {
    /// Looping takes with their direction groups, a simple page of pictures or videos (CL-876), or a list with one open item.
    case cards, pictures, comparison

    static let takeFields = ["character", "animation_label", "direction", "take"]

    init(schema: WatchValue) {
        let layout = schema["layout"]
        if layout["kind"].string == "video_compare", layout["loop"].bool == true,
           Set(Self.columns(schema)).isSuperset(of: ["character", "animation_label", "direction"]) {
            self = .cards
        } else if Self.hasPictures(schema) {
            self = .pictures
        } else {
            self = .comparison
        }
    }

    var showsCards: Bool { self != .comparison }

    private static func hasPictures(_ schema: WatchValue) -> Bool {
        switch schema["layout"]["kind"].string {
        case "image_compare", "video_compare": true
        case "generic", nil: schema["slots"].array.contains { $0["kind"].string == "image" }
        default: false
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
