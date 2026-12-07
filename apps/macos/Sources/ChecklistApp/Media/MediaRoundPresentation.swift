import ChecklistOwner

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
    static func make(_ row: MediaRow) -> String {
        let metadata = row.record["metadata"]
        let fields = MediaRoundPresentation.takeFields
        let values = fields.compactMap { metadata[$0].display }.filter { !$0.isEmpty }
        return values.isEmpty ? row.title : values.joined(separator: " · ")
    }
}
