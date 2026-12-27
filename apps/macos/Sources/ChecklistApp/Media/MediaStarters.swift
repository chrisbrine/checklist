import ChecklistOwner

package enum MediaStarter: String, CaseIterable, Identifiable {
    case generic = "Text and images", story = "Story text", animation = "Character animation images"
    case video = "Video takes", animationVideo = "Animation takes", audio = "Audio takes"

    package var id: String { rawValue }

    package var wireID: String {
        switch self {
        case .generic: "generic"
        case .story: "text"
        case .animation: "animation"
        case .video: "video"
        case .animationVideo: "animation_video"
        case .audio: "audio"
        }
    }

    // The same six draft definitions as the old app. Adoption still requires
    // the exact server-issued draft ID and observation token.
    package func schema(title: String) -> WatchValue {
        var schema: [String: WatchValue] = [
            "schema_version": .integer(1), "name": .string(title),
            "slots": .array([slot("text", kind: "text"), slot("image", kind: "image")]),
            "layout": .object(["kind": .string("generic")])
        ]
        switch self {
        case .generic: break
        case .story:
            schema["slots"] = .array([.object(["id": .string("text"), "kind": .string("text"), "required": .boolean(true)])])
            schema["layout"] = layout("text_compare", primary: "text")
        case .animation:
            schema["fields"] = .array(animationFields(required: false))
            schema["layout"] = layout("image_compare", primary: "image")
        case .video, .audio:
            let kind = self == .video ? "video" : "audio"
            schema["slots"] = .array([slot("take", kind: kind, title: "Take"),
                                      slot("reference", kind: kind, title: "Reference")])
            schema["layout"] = layout(kind + "_compare", primary: "take", reference: "reference")
        case .animationVideo: return .object(schema.merging(animationVideoFields()) { _, new in new })
        }
        return .object(schema)
    }

    private func animationVideoFields() -> [String: WatchValue] {
        [
            "fields": .array(animationFields(required: true) + [
                field("take", title: "Take"), field("hint", kind: "long_text", title: "Hint", material: false),
                field("frame_rate", kind: "number", title: "Frame rate (fps)")
            ]),
            "slots": .array([slot("take", kind: "video", title: "Take"),
                              slot("model_sheet", kind: "image", title: "Model sheet"),
                              slot("concept_art", kind: "image", title: "Concept art"),
                              slot("reference", kind: "video", title: "Earlier take")]),
            "layout": .object([
                "kind": .string("video_compare"), "primary_slot_id": .string("take"),
                "reference_slot_ids": .array(["model_sheet", "concept_art", "reference"].map(WatchValue.string)),
                "loop": .boolean(true), "frame_rate_field_id": .string("frame_rate"), "review_in_draft": .boolean(true)
            ])
        ]
    }

    private func animationFields(required: Bool) -> [WatchValue] {
        var direction = field("direction", kind: "choice", title: required ? "Direction" : nil, required: required).fields
        direction["choices"] = .array(["N", "NE", "E", "SE", "S", "SW", "W", "NW"].map(WatchValue.string))
        return [field("character", title: required ? "Character" : nil, required: required),
                field("animation_label", title: required ? "Action" : nil, required: required), .object(direction)]
    }

    private func field(_ id: String, kind: String = "short_text", title: String?, material: Bool = true,
                       required: Bool = false) -> WatchValue {
        var fields = slot(id, kind: kind, title: title).fields
        fields["material"] = .boolean(material)
        if required { fields["required"] = .boolean(true) }
        return .object(fields)
    }

    private func slot(_ id: String, kind: String, title: String? = nil) -> WatchValue {
        var fields: [String: WatchValue] = ["id": .string(id), "kind": .string(kind), "material": .boolean(true)]
        fields["label"] = title.map(WatchValue.string)
        return .object(fields)
    }

    private func layout(_ kind: String, primary: String, reference: String? = nil) -> WatchValue {
        var fields: [String: WatchValue] = ["kind": .string(kind), "primary_slot_id": .string(primary)]
        fields["reference_slot_id"] = reference.map(WatchValue.string)
        return .object(fields)
    }
}
