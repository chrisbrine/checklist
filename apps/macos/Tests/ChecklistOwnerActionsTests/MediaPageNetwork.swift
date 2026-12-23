import AVFoundation
import ImageIO
import SwiftUI
import UniformTypeIdentifiers
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistStyle
@testable import ChecklistTransport

/// A clip like the waiting ones: H.264, 512 x 512, 8 frames, 8 frames per second, 1.0 second, no sound.
/// Its background tells the clip, and a white bar in one of eight columns tells the frame.
enum PageClip {
    static let shades: [CGFloat] = [0.1, 0.3, 0.5, 0.7]
    /// How a video without colour information shows these shades.
    static let drawnShades = [0.16, 0.41, 0.6, 0.76]

    static func movie(_ clip: Int) async throws -> Data {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("clip-\(UUID().uuidString).mp4")
        defer { try? FileManager.default.removeItem(at: url) }
        let writer = try AVAssetWriter(outputURL: url, fileType: .mp4)
        let input = AVAssetWriterInput(mediaType: .video, outputSettings: [
            AVVideoCodecKey: AVVideoCodecType.h264, AVVideoWidthKey: 512, AVVideoHeightKey: 512,
        ])
        let frames = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: input, sourcePixelBufferAttributes: [
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA, kCVPixelBufferCGImageCompatibilityKey as String: true,
        ])
        writer.add(input)
        writer.startWriting()
        writer.startSession(atSourceTime: .zero)
        for number in 0..<8 {
            while !input.isReadyForMoreMediaData { try await Task.sleep(for: .milliseconds(2)) }
            var buffer: CVPixelBuffer?
            CVPixelBufferCreate(nil, 512, 512, kCVPixelFormatType_32BGRA, nil, &buffer)
            guard let buffer else { throw CocoaError(.fileWriteUnknown) }
            CVPixelBufferLockBaseAddress(buffer, [])
            draw(clip, number, size: (512, 512), into: CVPixelBufferGetBaseAddress(buffer), row: CVPixelBufferGetBytesPerRow(buffer))
            CVPixelBufferUnlockBaseAddress(buffer, [])
            frames.append(buffer, withPresentationTime: CMTime(value: CMTimeValue(number), timescale: 8))
        }
        input.markAsFinished()
        writer.endSession(atSourceTime: CMTime(value: 1, timescale: 1))
        await writer.finishWriting()
        return try Data(contentsOf: url)
    }

    /// A model sheet, much wider or much taller than a take.
    static func sheet(width: Int, height: Int) throws -> Data {
        var pixels = Data(count: width * height * 4)
        let image = pixels.withUnsafeMutableBytes { draw(3, 0, size: (width, height), into: $0.baseAddress, row: width * 4)?.makeImage() }
        let data = NSMutableData()
        guard let image, let target = CGImageDestinationCreateWithData(data, UTType.png.identifier as CFString, 1, nil)
        else { throw CocoaError(.fileWriteUnknown) }
        CGImageDestinationAddImage(target, image, nil)
        CGImageDestinationFinalize(target)
        return data as Data
    }

    @discardableResult
    private static func draw(_ clip: Int, _ number: Int, size: (Int, Int), into base: UnsafeMutableRawPointer?, row: Int) -> CGContext? {
        let (width, height) = size
        let context = CGContext(data: base, width: width, height: height, bitsPerComponent: 8, bytesPerRow: row, space: CGColorSpaceCreateDeviceRGB(),
                                bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
        context?.setFillColor(gray: shades[clip % shades.count], alpha: 1)
        context?.fill(CGRect(x: 0, y: 0, width: width, height: height))
        context?.setFillColor(gray: 1, alpha: 1)
        context?.fill(CGRect(x: number * width / 8, y: height / 4, width: width / 8, height: height / 2))
        return context
    }
}

/// One open round of animation takes on the server, shaped like the waiting ones.
final class MediaPageNetwork: @unchecked Sendable {
    struct Take: Sendable {
        var suggestion: (disposition: String, note: String)?
        /// Slot and file name of each original.
        var files: [(slot: String, name: String)] = [("take", "take.mp4")]
    }

    static let note = "Good. Both open palms scoop low and come up together, so it reads as picking things up. Small flaws: the hands stop at " +
        "his waist and never reach the sack, and the arms jump a little when the clip starts again. Judged from the single pictures."
    static let hint = "Grub bends, scoops small things off the ground with both hands and stands up with them, again and again. The scene adds " +
        "the acorns. Scenes: he repacks his acorn sack while the others talk, and he picks up one acorn. Look at: the hands stop at his waist."

    let takes: [Take]
    /// Every decision command with its fields.
    let decisions = Record<(method: String, fields: [String: String])>()
    /// An item whose target changed, a path that fails now, and one that answers late.
    let replaced = Record<Int>(), failing = Record<String?>(), slow = Record<String?>()
    private let decided = Record<(item: Int, disposition: String)>(), dismissed = Record<Int>(), leases = Record<String>()
    private let clips: [Data], sheet: Data
    private let grant = UUID().uuidString.lowercased()

    init(_ takes: [Take], sheet: (width: Int, height: Int) = (1_600, 600)) async throws {
        self.takes = takes
        var clips: [Data] = []
        for clip in 0..<4 { clips.append(try await PageClip.movie(clip)) }
        self.clips = clips
        self.sheet = try PageClip.sheet(width: sheet.width, height: sheet.height)
    }

    var downloads: Int { leases.values.count }

    @MainActor func open(size: CGSize = CGSize(width: 868, height: 636), scale: CGFloat = 1, mode: ColorScheme = .light, windows: Int = 1,
                         _ test: ([HostedView], OwnerFixture) async throws -> Void) async throws {
        let fixture = try OwnerFixture { [self] request, reply, service in
            guard let path = slow.values.last ?? nil, request.path.contains(path) else { return respond(request, reply, service) }
            DispatchQueue.global().asyncAfter(deadline: .now() + 0.5) { _ = self.respond(request, reply, service) }
            return true
        }
        try await fixture.withSession { _ in
            let configuration = try await ProjectMediaConfiguration.read(project: "p", client: fixture.client, namespace: "page", countingTakes: true)
            let views = (0..<windows).map { _ in
                HostedView(MediaWorkspace(project: "p", client: fixture.client, configuration: configuration) { _ in }
                    .environment(\.checklistTextScale, scale).font(.system(size: 13 * scale))
                    .background(Color(nsColor: .windowBackgroundColor)).colorScheme(mode), size: size, mode: mode)
            }
            defer { views.forEach { $0.close() } }
            try await test(views, fixture)
        }
    }

    static func name(_ item: Int) -> String { "Grub · Gather · South-east · Take \(item + 1)" }

    private func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        if let path = failing.values.last ?? nil, request.path.contains(path) { reply.json(503, ["error": ["code": "STORE_UNAVAILABLE"]]); return true }
        switch request.path {
        case "/v1/workspace":
            let rows = takes.indices.filter { disposition($0) == "pending" }.map { index in
                mediaEntry(item(index), state: "open", target: target(index)).merging(["round_id": "round"]) { $1 }
            }
            OwnerFixture.respond(reply, data: ["owner_inbox": ["version": 1, "status": "open", "actionable_count": rows.count, "has_more": false,
                                                               "next_cursor": NSNull(), "rows": rows]])
        case "/v1/queries/media_navigation":
            OwnerFixture.respond(reply, data: ["types": [["id": "video", "title": "Animation takes", "project_id": "p", "enabled": true]]])
        case "/v1/queries/media_round_header": OwnerFixture.respond(reply, data: round)
        case "/v1/queries/media_round_page": OwnerFixture.respond(reply, data: ["rows": [round], "offset": 0, "has_more": false])
        case "/v1/queries/media_item_page":
            OwnerFixture.respond(reply, data: ["round_id": "round", "has_more": false, "next_cursor": NSNull(), "counts": [:],
                                               "rows": takes.indices.map(row)])
        case "/v1/queries/media_item_get":
            takes.indices.first { request.query?.components(separatedBy: "&").contains("item_id=\(item($0))") == true }.map { OwnerFixture.respond(reply, data: detail($0)) }
        case "/v1/commands/media_original_read": return lease(request, reply, service)
        case "/v1/commands/media_decide", "/v1/commands/media_adopt_suggestion", "/v1/commands/media_suggestion_dismiss":
            command(request, reply, service)
        default: return transfer(request, reply)
        }
        return true
    }

    private func item(_ index: Int) -> String { "item-\(index)" }
    private func target(_ index: Int) -> String { "target-\(index)" + String(repeating: "x", count: replaced.values.filter { $0 == index }.count) }
    private func disposition(_ index: Int) -> String { decided.values.last { $0.item == index }?.disposition ?? "pending" }
    private func revision(_ index: Int) -> Int { 3 + decided.values.filter { $0.item == index }.count }
    private func reference(_ index: Int, _ slot: Int) -> String {
        String(format: "00000000-0000-4000-8000-%04d%04d%04d", replaced.values.count { $0 == index }, index, slot)
    }

    private func metadata(_ index: Int) -> [String: Any] {
        ["character": "Grub", "animation_label": "gather", "direction": "SE", "take": "take \(index + 1)", "frame_rate": 8, "hint": Self.hint]
    }

    private func bytes(_ index: Int, _ name: String) -> Data {
        name.hasSuffix(".png") ? sheet : clips[(index + (name.contains("earlier") ? 1 : 0)) % clips.count]
    }

    private var round: [String: Any] {
        let slots = [("take", "Take"), ("model_sheet", "Model sheet"), ("concept_art", "Concept art"), ("reference", "Earlier take")]
        return ["id": "round", "project_id": "p", "type_id": "video", "title": "Chapter 1 quests, part A: Posy reach, Grub gather, Scamper set down",
                "state": "open", "revision": 2 + dismissed.values.count, "observed_context_token": "context", "attention": [[String: Any]](),
                "manifest": ["id": "manifest", "digest": fixtureDigest],
                "type_revision": ["schema": [
                    "layout": ["kind": "video_compare", "loop": true, "review_in_draft": true, "primary_slot_id": "take",
                               "reference_slot_ids": ["model_sheet", "concept_art", "reference"]],
                    "slots": slots.map { ["id": $0.0, "label": $0.1] },
                    "fields": ["character", "animation_label", "direction", "take", "hint", "frame_rate"].map { ["id": $0] },
                ]]]
    }

    private func row(_ index: Int) -> [String: Any] {
        ["id": item(index), "title": "Item \(index)", "target_id": target(index), "disposition": disposition(index), "metadata": metadata(index)]
    }

    private func detail(_ index: Int) -> [String: Any] {
        let take = takes[index], candidate = "candidate-\(index)"
        let originals = take.files.enumerated().map { slot, file -> [String: Any] in
            let data = bytes(index, file.name)
            return ["reference_id": reference(index, slot), "object_id": reference(index, slot), "object_version": 1, "name": file.name,
                    "size": data.count, "sha256": data.ownerDigest, "availability": "available"]
        }
        let slots = zip(take.files, originals).map { file, original in original.merging(["slot_id": file.slot]) { $1 } }
        var detail: [String: Any] = [
            "id": item(index), "project_id": "p", "round_id": "round", "revision": revision(index), "published": true, "publication_ready": true,
            "disposition": disposition(index), "owner_dispositions": ["accepted", "changes_requested", "needs_look", "excluded"],
            "originals": originals, "candidates": [["id": candidate, "slots": slots]],
            "target": ["id": target(index), "title": "Item \(index)", "revision": 1, "review_basis_signature": Data(target(index).utf8).ownerDigest,
                       "candidate_ids": [candidate], "attachment_reference_ids": [String](), "manifest_id": "manifest", "metadata": metadata(index)],
        ]
        if disposition(index) != "pending" { detail["decision"] = ["disposition": disposition(index), "origin": "human_ui"] }
        if let suggestion = take.suggestion, !dismissed.values.contains(index) {
            detail["agent_suggestions"] = [["id": "suggestion-\(index)", "disposition": suggestion.disposition, "note": suggestion.note,
                                            "author_display": "Recorded worker", "source": "agent"]]
        }
        return detail
    }

    private func lease(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        guard let id = request.fields["reference_id"] as? String, let (index, slot) = place(id) else { return false }
        leases.add(id)
        let file = takes[index].files[slot], data = bytes(index, file.name)
        let expires = ISO8601DateFormatter().string(from: Date().addingTimeInterval(180))
        OwnerFixture.respond(reply, data: [
            "lease_id": UUID().uuidString.lowercased(), "expires_at": expires, "reference_id": id,
            "attachment": ["id": id, "name": file.name, "object_version": 1, "size": data.count, "sha256": data.ownerDigest],
            "transfer": ["url": service.origin.description + "/checklist-managed/projects/p/" + id + "?shape=fixture", "headers": ["x-checklist-grant": grant],
                         "expires_at": expires],
        ])
        return true
    }

    private func place(_ id: String) -> (Int, Int)? {
        for index in takes.indices { for slot in takes[index].files.indices where reference(index, slot) == id { return (index, slot) } }
        return nil
    }

    private func transfer(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        guard request.path.hasPrefix("/checklist-managed/"), request.headers["x-checklist-grant"] == grant,
              let (index, slot) = place(String(request.path.split(separator: "/").last ?? "")) else { return false }
        reply.send(200, bytes: bytes(index, takes[index].files[slot].name), headers: ["Cache-Control": "no-store"])
        return true
    }

    /// Checks the fences of a decision as the server does, for the one item and target that it names.
    private func command(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) {
        let fields = request.fields, items = fields["items"] as? [[String: Any]] ?? [], method = request.path.split(separator: "/").last.map(String.init) ?? ""
        let suggested = takes.indices.first { "suggestion-\($0)" == fields["suggestion_id"] as? String }
        if method == "media_suggestion_dismiss" {
            if let suggested { dismissed.add(suggested) }
            return OwnerFixture.accept(request, using: service, reply, data: ["id": "round"], allowed: suggested != nil)
        }
        guard let named = items.first, items.count == 1, let index = takes.indices.first(where: { item($0) == named["item_id"] as? String }),
              named["target_id"] as? String == target(index), named["expected_revision"] as? Int == revision(index),
              fields["manifest_id"] as? String == "manifest", method == "media_decide" || suggested == index else {
            return OwnerFixture.accept(request, using: service, reply, data: [:], allowed: false)
        }
        let choice = fields["disposition"] as? String ?? takes[index].suggestion?.disposition ?? ""
        OwnerFixture.accept(request, using: service, reply, data: ["target_id": target(index), "disposition": choice])
        decisions.add((method, ["item": item(index), "disposition": choice, "note": fields["note"] as? String ?? "",
                                "winner": fields["winner_id"] as? String ?? "", "suggestion": fields["suggestion_id"] as? String ?? ""]))
        decided.add((index, choice))
    }
}
