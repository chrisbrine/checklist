import AVFoundation
import ImageIO
import SwiftUI
@_exported import ChecklistTestViews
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

    static func movie(_ clip: Int, size: (width: Int, height: Int) = (512, 512)) async throws -> Data {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("clip-\(UUID().uuidString).mp4")
        defer { try? FileManager.default.removeItem(at: url) }
        let writer = try AVAssetWriter(outputURL: url, fileType: .mp4)
        let input = AVAssetWriterInput(mediaType: .video, outputSettings: [
            AVVideoCodecKey: AVVideoCodecType.h264, AVVideoWidthKey: size.width, AVVideoHeightKey: size.height,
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
            CVPixelBufferCreate(nil, size.width, size.height, kCVPixelFormatType_32BGRA, nil, &buffer)
            guard let buffer else { throw CocoaError(.fileWriteUnknown) }
            CVPixelBufferLockBaseAddress(buffer, [])
            draw(clip, number, size: size, into: CVPixelBufferGetBaseAddress(buffer), row: CVPixelBufferGetBytesPerRow(buffer))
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
        /// The second file is a second candidate.
        var isPair = false
    }

    /// What an agent suggests now for an item.
    struct Advice: Sendable {
        let item: Int
        var id = "corrected"
        let disposition, note: String
        var winner: String?
    }

    static let note = "Good. Both open palms scoop low and come up together, so it reads as picking things up. Small flaws: the hands stop at " +
        "his waist and never reach the sack, and the arms jump a little when the clip starts again. Judged from the single pictures."
    static let hint = "Grub bends, scoops small things off the ground with both hands and stands up with them, again and again. The scene adds " +
        "the acorns. Scenes: he repacks his acorn sack while the others talk, and he picks up one acorn. Look at: the hands stop at his waist."

    /// How a decision goes wrong. The request is lost, or it arrives only after the app has asked for it, or only its reply is lost.
    enum Loss { case request, late, reply }

    let takes: [Take]
    /// A round of still pictures, with its state. Nil means animation takes.
    let stills: String?
    /// Every decision command with its fields.
    let decisions = Record<(method: String, fields: [String: String])>()
    /// An item whose target changed, a path that fails now, and one that answers late.
    let replaced = Record<Int>(), failing = Record<String?>(), slow = Record<String?>()
    let advice = Record<Advice>(), contexts = Record<String>()
    /// Other bytes for the take of an item. The item names their digest, or still that of the right file.
    let faults = Record<(item: Int, bytes: Data?, isNamed: Bool)>()
    /// The outcome of the next decisions: "pending" leaves it open.
    let outcome = Record<String?>()
    /// An item whose read is refused, whether decisions are refused, and the longest random time in seconds that an item read or a decision takes.
    let refused = Record<Int?>(), denied = Record<Bool>(), jitter = Record<Double>(), sending = Record<Double>()
    /// How the next decisions go wrong, whether a 404/410 is not the server's own, and whether the round is deleted or receipts expired.
    let loss = Record<Loss?>(), foreign = Record<Bool>(), foreignHeader = Record<Bool>(), dismissed = Record<Int>()
    let isDeleted = Record<Bool>(), isExpired = Record<Bool>()
    private let sent = Record<(id: String, item: Int)>(), late = Record<(id: String, arrive: @Sendable () -> Void)>()
    private let decided = Record<(item: Int, disposition: String)>(), leases = Record<String>()
    private let clips: [Data], sheet: Data
    private let grant = UUID().uuidString.lowercased()

    init(_ takes: [Take], sheet: (width: Int, height: Int) = (1_600, 600), stills: String? = nil) async throws {
        (self.takes, self.stills) = (takes, stills)
        var clips: [Data] = []
        for clip in 0..<4 { clips.append(try await PageClip.movie(clip)) }
        self.clips = clips
        self.sheet = try PageClip.sheet(width: sheet.width, height: sheet.height)
    }

    var downloads: Int { leases.values.count }

    @MainActor func open(size: CGSize = CGSize(width: 868, height: 1_300), scale: CGFloat = 1, mode: ColorScheme = .light, windows: Int = 1,
                         _ test: ([HostedView], OwnerFixture) async throws -> Void) async throws {
        let fixture = try OwnerFixture { [self] request, reply, service in
            guard let delay = delay(request.path) else { return respond(request, reply, service) }
            DispatchQueue.global().asyncAfter(deadline: .now() + delay) { _ = self.respond(request, reply, service) }
            return true
        }
        try await fixture.withSession { _ in
            var views: [HostedView] = []
            for _ in 0..<windows { views.append(try await Self.page(fixture, size: size, scale: scale, mode: mode)) }
            defer { views.forEach { $0.close() } }
            try await test(views, fixture)
        }
    }

    private func delay(_ path: String) -> Double? {
        if let slow = slow.values.last ?? nil, path.contains(slow) { return 0.5 }
        if path.hasSuffix("media_decide") { return sending.values.last }
        return path.hasSuffix("media_item_get") ? jitter.values.last.map { .random(in: 0...$0) } : nil
    }

    /// The page as the app shows it, with the decisions that the owner has not sent.
    @MainActor static func page(_ fixture: OwnerFixture, size: CGSize = CGSize(width: 868, height: 1_300), scale: CGFloat = 1,
                                mode: ColorScheme = .light) async throws -> HostedView {
        let configuration = try await ProjectMediaConfiguration.read(project: "p", client: fixture.client, namespace: UUID().uuidString, countingTakes: true)
        return HostedView(MediaWorkspace(project: "p", client: fixture.client, configuration: configuration) { _ in }
            .environment(\.checklistTextScale, scale).font(.system(size: 13 * scale))
            .background(Color(nsColor: .windowBackgroundColor)).colorScheme(mode), size: size, mode: mode)
    }

    /// The notes that this Mac keeps for the owner, by item, from the journal and after every running save.
    @MainActor static func notes(_ fixture: OwnerFixture) async throws -> [OpaqueID: WatchValue] {
        _ = try await MediaRoundDesk.notes(fixture.client, .init("p", "round"))
        return try await MediaClientPort(fixture.client, .init("p", "round")).notes()
    }

    static func name(_ item: Int) -> String { "Grub · Gather · South-east · Take \(item + 1)" }

    private func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        if let path = failing.values.last ?? nil, request.path.contains(path) { reply.json(503, ["error": ["code": "STORE_UNAVAILABLE"]]); return true }
        switch request.path {
        case "/v1/workspace": OwnerFixture.respond(reply, data: ["owner_inbox": inbox(request.query?.contains("owner_inbox_status=answered") == true)])
        case "/v1/queries/media_navigation":
            OwnerFixture.respond(reply, data: ["types": [["id": "video", "title": "Animation takes", "project_id": "p", "enabled": true]]])
        case "/v1/queries/media_round_header": roundHeader(reply)
        case "/v1/queries/media_round_page":
            let isListed = request.query?.contains("state=\(stills ?? "open")") == true
            OwnerFixture.respond(reply, data: ["rows": isListed ? [round] : [], "offset": 0, "has_more": false])
        case "/v1/queries/media_item_page":
            OwnerFixture.respond(reply, data: ["round_id": "round", "has_more": false, "next_cursor": NSNull(), "counts": [:],
                                               "rows": takes.indices.map(row)])
        case "/v1/queries/media_item_get": item(request, reply)
        case "/v1/commands/media_original_read": return lease(request, reply, service)
        case "/v1/commands/media_decide", "/v1/commands/media_adopt_suggestion", "/v1/commands/media_suggestion_dismiss":
            command(request, reply, service)
        default: return lookUp(request, reply)
        }
        return true
    }

    private func roundHeader(_ reply: LoopbackHTTPS.Reply) {
        if isDeleted.values.last == true {
            reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: foreignHeader.values.last == true ? [:] : ["Cache-Control": "no-store"])
        } else { OwnerFixture.respond(reply, data: round) }
    }

    private func inbox(_ isAnswered: Bool) -> [String: Any] {
        let rows = takes.indices.filter { disposition($0) == "pending" }.map { index in
            ["id": item(index), "kind": "media", "project_id": "p", "project_name": "Fixture project", "title": "Waiting take \(index)", "status": "open",
             "target_id": target(index), "round_id": "round", "round_state": "open"]
        }
        return ["version": 1, "status": isAnswered ? "answered" : "open", "actionable_count": rows.count, "has_more": false, "next_cursor": NSNull(),
                "rows": isAnswered ? [] : rows]
    }

    private func item(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) {
        if isDeleted.values.last == true { return reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"]) }
        if Self.names(refused.values.last ?? nil, request) { return reply.json(503, ["error": ["code": "STORE_UNAVAILABLE"]]) }
        takes.indices.first { Self.names($0, request) }.map { OwnerFixture.respond(reply, data: detail($0)) }
    }

    private func item(_ index: Int) -> String { "item-\(index)" }
    private static func names(_ item: Int?, _ request: LoopbackHTTPS.Request) -> Bool {
        item.map { request.query?.components(separatedBy: "&").contains("item_id=item-\($0)") == true } ?? false
    }
    private func target(_ index: Int) -> String { "target-\(index)" + String(repeating: "x", count: replaced.values.filter { $0 == index }.count) }
    private func disposition(_ index: Int) -> String { decided.values.last { $0.item == index }?.disposition ?? "pending" }
    private func revision(_ index: Int) -> Int { 3 + decided.values.count { $0.item == index } + replaced.values.count { $0 == index } }
    private func reference(_ index: Int, _ slot: Int) -> String {
        String(format: "00000000-0000-4000-8000-%04d%04d%04d", replaced.values.count { $0 == index }, index, slot)
    }

    private func metadata(_ index: Int) -> [String: Any] {
        stills != nil ? ["card": "Card \(index)"] : ["character": "Grub", "animation_label": "gather", "direction": "SE", "take": "take \(index + 1)", "frame_rate": 8, "hint": Self.hint]
    }

    /// What the item says about a file, and what the server sends for it.
    private func bytes(_ index: Int, _ name: String, sent: Bool) -> Data {
        if name == "take.mp4", let fault = faults.values.last(where: { $0.item == index }), let bytes = fault.bytes, sent || fault.isNamed { return bytes }
        return bytes(index, name)
    }

    private func bytes(_ index: Int, _ name: String) -> Data {
        name.hasSuffix(".png") ? sheet : clips[(index + (name.contains("earlier") ? 1 : 0)) % clips.count]
    }

    /// Like the round of the card fronts in HEIR-1137.
    private func stillRound(_ state: String) -> [String: Any] {
        ["id": "round", "project_id": "p", "type_id": "video", "title": "Pick a look", "state": state, "revision": 2,
         "observed_context_token": "context", "attention": [[String: Any]](), "manifest": ["id": "manifest", "digest": fixtureDigest],
         "type_revision": ["schema": [
            "layout": ["kind": "image_compare", "review_in_draft": true, "primary_slot_id": "front", "reference_slot_ids": ["approved"]],
            "slots": [["id": "front", "label": "Card front", "kind": "image"], ["id": "approved", "label": "Approved image", "kind": "image"]],
            "fields": [["id": "card"]],
         ]]]
    }

    private var round: [String: Any] {
        if let stills { return stillRound(stills) }
        let slots = [("take", "Take"), ("model_sheet", "Model sheet"), ("concept_art", "Concept art"), ("reference", "Earlier take")]
        return ["id": "round", "project_id": "p", "type_id": "video", "title": "Chapter 1 quests, part A: Posy reach, Grub gather, Scamper set down",
                "state": "open", "revision": 2 + dismissed.values.count, "observed_context_token": contexts.values.last ?? "context", "attention": [[String: Any]](),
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
        let take = takes[index], candidate = "candidate-\(index)", fronts = take.files.count { $0.slot == "front" }
        let candidates = fronts > 1 ? (0..<fronts).map { "\(candidate)-\($0)" } : take.isPair ? [candidate, candidate + "-b"] : [candidate]
        let originals = take.files.enumerated().map { slot, file -> [String: Any] in
            let data = bytes(index, file.name, sent: false)
            return ["reference_id": reference(index, slot), "object_id": reference(index, slot), "object_version": 1, "name": file.name,
                    "size": data.count, "sha256": data.ownerDigest, "availability": "available"]
        }
        let slots = zip(take.files, originals).map { file, original in original.merging(["slot_id": file.slot]) { $1 } }
        var detail: [String: Any] = [
            "id": item(index), "project_id": "p", "round_id": "round", "revision": revision(index), "published": true, "publication_ready": true,
            "disposition": disposition(index), "owner_dispositions": ["accepted", "changes_requested", "needs_look", "excluded"],
            "originals": originals,
            "candidates": candidates.enumerated().map { ["id": $1, "slots": take.isPair ? [slots[$0]] : fronts > 1 ? [slots[$0]] + ($0 == 0 ? Array(slots.dropFirst(fronts)) : []) : slots] },
            "target": ["id": target(index), "title": "Item \(index)", "revision": 1, "review_basis_signature": Data(target(index).utf8).ownerDigest,
                       "candidate_ids": candidates, "attachment_reference_ids": [String](), "manifest_id": "manifest", "metadata": metadata(index)],
        ]
        if disposition(index) != "pending" { detail["decision"] = ["disposition": disposition(index), "origin": "human_ui"] }
        if let advice = advised(index) {
            detail["agent_suggestions"] = [["id": advice.id, "disposition": advice.disposition, "note": advice.note,
                                            "author_display": "Recorded worker", "source": "agent"]]
            detail["suggestions"] = [["id": advice.id, "winner_id": advice.winner ?? candidate]]
        }
        return detail
    }

    private func advised(_ index: Int) -> Advice? {
        if let latest = advice.values.last(where: { $0.item == index }) { return latest }
        guard let first = takes[index].suggestion, !dismissed.values.contains(index) else { return nil }
        return .init(item: index, id: "suggestion-\(index)", disposition: first.disposition, note: first.note)
    }

    private func lease(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        guard let id = request.fields["reference_id"] as? String, let (index, slot) = place(id) else { return false }
        leases.add(id)
        let file = takes[index].files[slot], data = bytes(index, file.name, sent: false)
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

    /// Every other command is a lookup by its ID.
    private func lookUp(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        guard request.path.hasPrefix("/v1/commands/") else { return transfer(request, reply) }
        receipt(String(request.path.split(separator: "/").last ?? ""), reply)
        return true
    }

    private func transfer(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        guard request.path.hasPrefix("/checklist-managed/"), request.headers["x-checklist-grant"] == grant,
              let (index, slot) = place(String(request.path.split(separator: "/").last ?? "")) else { return false }
        reply.send(200, bytes: bytes(index, takes[index].files[slot].name, sent: true), headers: ["Cache-Control": "no-store"])
        return true
    }

    /// Checks the fences of a decision as the server does, for the one item and target that it names.
    private func fencedItem(_ fields: [String: Any]) -> Int? {
        let items = fields["items"] as? [[String: Any]] ?? []
        guard let named = items.first, items.count == 1, let index = takes.indices.first(where: { item($0) == named["item_id"] as? String }),
              named["target_id"] as? String == target(index), named["expected_revision"] as? Int == revision(index),
              fields["manifest_id"] as? String == "manifest" else { return nil }
        return index
    }

    private func command(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) {
        let fields = request.fields, method = request.path.split(separator: "/").last.map(String.init) ?? ""
        let suggested = takes.indices.first { advised($0)?.id == fields["suggestion_id"] as? String }
        if method == "media_suggestion_dismiss" {
            if let suggested { dismissed.add(suggested) }
            return OwnerFixture.accept(request, using: service, reply, data: ["id": "round"], allowed: suggested != nil)
        }
        guard let index = fencedItem(fields), method == "media_decide" || suggested == index, denied.values.last != true else {
            return OwnerFixture.accept(request, using: service, reply, data: [:], allowed: false)
        }
        let choice = fields["disposition"] as? String ?? advised(index)?.disposition ?? ""
        let id = request.headers["checklist-command-id"] ?? ""
        let decision = ["item": item(index), "disposition": choice, "note": fields["note"] as? String ?? "",
                        "winner": fields["winner_id"] as? String ?? "", "suggestion": fields["suggestion_id"] as? String ?? ""]
        let arrive: @Sendable () -> Void = { [self] in
            sent.add((id, index))
            decisions.add((method, decision))
            decided.add((index, choice))
        }
        if let loss = loss.values.last ?? nil {
            if loss == .late { late.add((id, arrive)) } else if loss == .reply { arrive() }
            return reply.json(503, ["error": ["code": "STORE_UNAVAILABLE"]])
        }
        let answer = ["target_id": target(index), "disposition": choice]
        arrive()
        if outcome.values.last ?? nil != nil { receipt(id, reply) } else { OwnerFixture.accept(request, using: service, reply, data: answer) }
    }

    private func receipt(_ id: String, _ reply: LoopbackHTTPS.Reply) {
        let headers = foreign.values.last == true ? [:] : ["Cache-Control": "no-store"]
        guard let item = sent.values.last(where: { $0.id == id })?.item else {
            // A late decision arrives just after the server has looked, so this answer does not know it yet.
            late.values.last { $0.id == id }?.arrive()
            return reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: headers)
        }
        if isExpired.values.last == true { return reply.json(410, ["error": ["code": "COMMAND_RESULT_EXPIRED"]], headers: headers) }
        let data = ["target_id": target(item), "disposition": disposition(item)]
        if outcome.values.last ?? nil == nil { reply.json(OwnerFixture.receipt(id, data: data), headers: ["Cache-Control": "no-store"]) }
        else { reply.json(202, ["command_id": id, "command_outcome": "accepted", "operation_id": UUID().uuidString.lowercased()], headers: ["Cache-Control": "no-store"]) }
    }
}
