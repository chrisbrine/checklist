import Foundation
import XCTest
@testable import ChecklistDetailFeatures

private struct NextStepFixture: Decodable {
    let cases: [NextStepCase]
}

private struct NextStepCase: Decodable {
    let name: String
    let now: String
    let statusName: String
    let statusReason: StepReason?
    let step: StepInput?
    let expected: ExpectedStep

    enum CodingKeys: String, CodingKey {
        case name, now, step, expected
        case statusName = "status_name"
        case statusReason = "status_reason"
    }
}

private struct StepReason: Decodable { let text: String }

private struct StepInput: Decodable {
    let known: [String]
    let ownerRequests: String?
    let firstRequestId: String?
    let life: String?
    let closedAs: String?
    let endedAt: String?
    let readiness: String?
    let hasBrief: Bool?
    let canonical: StepRef?
    let waitsFor: StepRef?
    let waitsCount: String?
    let holder: StepHolder?
    let ownerCanStart: Bool?
    let releaseHold: String?
    let gates: StepGates?
    let canComplete: Bool?
    let canPickUp: Bool?

    enum CodingKeys: String, CodingKey {
        case known, life, readiness, canonical, holder, gates
        case ownerRequests = "owner_requests"
        case firstRequestId = "first_request_id"
        case closedAs = "closed_as"
        case endedAt = "ended_at"
        case hasBrief = "has_brief"
        case waitsFor = "waits_for"
        case waitsCount = "waits_count"
        case ownerCanStart = "owner_can_start"
        case releaseHold = "release_hold"
        case canComplete = "can_complete"
        case canPickUp = "can_pick_up"
    }
}

private struct StepRef: Decodable { let id: String; let key: String; let title: String? }
private struct StepHolder: Decodable {
    let name: String?; let isOwner: Bool; let lastSignAt: String?; let quietAfter: String?
    let waiting: String?; let progress: String?
    enum CodingKeys: String, CodingKey {
        case name, waiting, progress
        case isOwner = "is_owner"; case lastSignAt = "last_sign_at"; case quietAfter = "quiet_after"
    }
}
private struct StepGates: Decodable { let open: String }

private struct ExpectedStep: Decodable, Equatable {
    let kind: String?
    let sentence: String?
    let button: String?
    let action: String?
    let targetId: String?
    static let empty = ExpectedStep(kind: nil, sentence: nil, button: nil, action: nil, targetId: nil)
    enum CodingKeys: String, CodingKey { case kind, sentence, button, action; case targetId = "target_id" }
}

private struct LinksFixture: Decodable { let cases: [LinkScanCase] }
private struct LinkScanCase: Decodable { let name: String; let text: String; let links: [String] }

private struct StepFaults {
    var unknownRequestsAsZero = false
    var missingGatesAsPassed = false
    var canceledAsDone = false
}

private struct StepEvalContext {
    let step: StepInput
    let known: Set<String>
    let statusName: String
    let statusReason: String?
    let now: Date
    let faults: StepFaults
}

private enum NextStepReference {
    private static func parseISO(_ raw: String) -> Date? {
        ISO8601DateFormatter().date(from: raw)
    }

    private static func formatDay(_ date: Date) -> String {
        let fmt = DateFormatter()
        fmt.locale = Locale(identifier: "en_GB")
        fmt.timeZone = TimeZone(secondsFromGMT: 0)
        fmt.dateFormat = "d MMMM"
        return fmt.string(from: date)
    }

    static func evaluate(_ item: NextStepCase, faults: StepFaults = .init()) -> ExpectedStep {
        guard let step = item.step, let now = parseISO(item.now) else { return .empty }
        let ctx = StepEvalContext(
            step: step, known: Set(step.known), statusName: item.statusName,
            statusReason: item.statusReason?.text, now: now, faults: faults
        )
        return walkOwner(ctx)
    }

    private static func daySuffix(_ ctx: StepEvalContext) -> String {
        guard ctx.known.contains("ended_at"), let raw = ctx.step.endedAt, let date = parseISO(raw) else { return "." }
        return " on \(formatDay(date))."
    }

    private static func walkOwner(_ ctx: StepEvalContext) -> ExpectedStep {
        if !ctx.known.contains("owner_requests") {
            guard ctx.faults.unknownRequestsAsZero else { return .empty }
        } else if let count = ctx.step.ownerRequests.flatMap(Int.init), count > 0 {
            return .init(kind: "owner_requests", sentence: "A question waits for you.",
                         button: "Answer in Needs You", action: "open_request", targetId: ctx.step.firstRequestId)
        }
        return walkLife(ctx)
    }

    private static func walkLife(_ ctx: StepEvalContext) -> ExpectedStep {
        guard ctx.known.contains("life") else { return .empty }
        if ctx.step.life == "trash" {
            return .init(kind: "trash", sentence: "This ticket is in Trash.", button: nil, action: nil, targetId: nil)
        }
        if ctx.step.life == "archived" { return archivedOutcome(ctx) }
        return walkCanonicalAndClosed(ctx)
    }

    private static func archivedOutcome(_ ctx: StepEvalContext) -> ExpectedStep {
        guard ctx.known.contains("closed_as") else { return .empty }
        let head = ctx.step.closedAs == "done" ? "Done, archived" : ctx.step.closedAs == "canceled" ? "Canceled, archived" : "Archived"
        return .init(kind: "archived", sentence: head + daySuffix(ctx), button: "Unarchive…", action: "ticket_form:archive", targetId: nil)
    }

    private static func walkCanonicalAndClosed(_ ctx: StepEvalContext) -> ExpectedStep {
        guard ctx.known.contains("canonical") else { return .empty }
        if let canon = ctx.step.canonical {
            return .init(kind: "canonical", sentence: "This is a duplicate of \(canon.key).",
                         button: "Open \(canon.key)", action: "open_ticket", targetId: canon.id)
        }
        guard ctx.known.contains("closed_as") else { return .empty }
        if let closed = ctx.step.closedAs { return closedOutcome(closed, ctx) }
        return walkWork(ctx)
    }

    private static func closedOutcome(_ closed: String, _ ctx: StepEvalContext) -> ExpectedStep {
        let mapped = ctx.faults.canceledAsDone && closed == "canceled" ? "done" : closed
        if mapped == "done" {
            return .init(kind: "done", sentence: "Done" + daySuffix(ctx), button: "Reopen…", action: "ticket_change:status", targetId: nil)
        }
        if mapped == "canceled" {
            let tail = ctx.statusReason.map { " \($0)" } ?? ""
            return .init(kind: "canceled", sentence: "Canceled" + daySuffix(ctx) + tail, button: "Reopen…", action: "ticket_change:status", targetId: nil)
        }
        return .init(kind: "closed_other", sentence: ctx.statusName, button: nil, action: nil, targetId: nil)
    }

    private static func walkWork(_ ctx: StepEvalContext) -> ExpectedStep {
        guard ctx.known.contains("readiness") else { return .empty }
        if ctx.step.readiness == "draft" {
            guard ctx.known.contains("has_brief") else { return .empty }
            return ctx.step.hasBrief == true
                ? .init(kind: "draft_with_brief", sentence: "Not ready for pickup yet.", button: "Mark Ready", action: "ticket_change:status", targetId: nil)
                : .init(kind: "draft_without_brief", sentence: "Write a brief before this can start.", button: "Edit…", action: "ticket_form:brief", targetId: nil)
        }
        guard ctx.known.contains("waits_for") else { return .empty }
        if let waits = ctx.step.waitsFor {
            let tail = waits.title.map { " \($0)" } ?? ""
            return .init(kind: "waits_for", sentence: "Waits for \(waits.key)\(tail)", button: "Open \(waits.key)", action: "open_ticket", targetId: waits.id)
        }
        guard ctx.known.contains("holder") else { return .empty }
        if let holder = ctx.step.holder { return evaluateHolder(holder, now: ctx.now) }
        return walkStartAndHold(ctx)
    }

    private static func evaluateHolder(_ holder: StepHolder, now: Date) -> ExpectedStep {
        if holder.isOwner {
            return .init(kind: "holder_owner", sentence: "You are working on this.", button: "Submit evidence…", action: "work_form:submit", targetId: nil)
        }
        let who = holder.name ?? "an agent"
        if let raw = holder.quietAfter, let deadline = parseISO(raw), now > deadline {
            let since = holder.lastSignAt.flatMap(parseISO) ?? deadline
            let mins = max(1, Int((now.timeIntervalSince(since) / 60).rounded()))
            return .init(kind: "holder_quiet", sentence: "No sign of \(who) for \(mins) minute\(mins == 1 ? "" : "s").",
                         button: "Check stopped work…", action: "work_form:check_stopped", targetId: nil)
        }
        let parts = [holder.waiting.map { "Waiting: \($0)" }, holder.progress].compactMap { $0 }
        let suffix = parts.isEmpty ? "" : " " + parts.joined(separator: " · ")
        return .init(kind: "holder_active", sentence: "\(who) works on this.\(suffix)", button: nil, action: nil, targetId: nil)
    }

    private static func walkStartAndHold(_ ctx: StepEvalContext) -> ExpectedStep {
        guard ctx.known.contains("owner_can_start") else { return .empty }
        if ctx.step.ownerCanStart == true {
            return .init(kind: "owner_can_start", sentence: "Yours to start.", button: "Start my work", action: "work_form:start", targetId: nil)
        }
        guard ctx.known.contains("release_hold") else { return .empty }
        if let hold = ctx.step.releaseHold {
            return .init(kind: "release_hold", sentence: "Held for release set \(hold).", button: nil, action: nil, targetId: nil)
        }
        return walkGates(ctx)
    }

    private static func walkGates(_ ctx: StepEvalContext) -> ExpectedStep {
        if !ctx.known.contains("gates") {
            guard ctx.faults.missingGatesAsPassed else { return .empty }
        } else if let open = ctx.step.gates.flatMap({ Int($0.open) }), open > 0 {
            return .init(kind: "gates_open", sentence: "Waits for a review.", button: "Prepare review…", action: "review_form:prepare", targetId: nil)
        }
        return walkCompletionAndPickup(ctx)
    }

    private static func walkCompletionAndPickup(_ ctx: StepEvalContext) -> ExpectedStep {
        guard ctx.known.contains("can_complete") else { return .empty }
        if ctx.step.canComplete == true {
            return .init(kind: "can_complete", sentence: "Ready to complete.", button: "Check and complete…", action: "work_form:complete", targetId: nil)
        }
        guard ctx.known.contains("can_pick_up") else { return .empty }
        if ctx.step.canPickUp == true {
            return .init(kind: "can_pick_up", sentence: "Ready for pickup.", button: nil, action: nil, targetId: nil)
        }
        if let reason = ctx.statusReason, !reason.isEmpty {
            return .init(kind: "reason", sentence: reason, button: nil, action: nil, targetId: nil)
        }
        return .empty
    }
}

final class NextStepAndLinksParityTests: XCTestCase {
    private var sharedDir: URL {
        URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent().appending(path: "Shared")
    }

    func testNextStepMatchesEverySharedCaseAndPlantedFaultsFail() throws {
        let data = try Data(contentsOf: sharedDir.appending(path: "next-step.json"))
        let fixture = try JSONDecoder().decode(NextStepFixture.self, from: data)
        XCTAssertGreaterThanOrEqual(fixture.cases.count, 25)
        for item in fixture.cases {
            XCTAssertEqual(NextStepReference.evaluate(item), item.expected, item.name)
        }
        let faults: [(String, StepFaults)] = [
            ("unknown owner_requests as 0", .init(unknownRequestsAsZero: true)),
            ("missing gates as passed", .init(missingGatesAsPassed: true)),
            ("canceled as done", .init(canceledAsDone: true)),
        ]
        for (label, fault) in faults {
            let diffs = fixture.cases.filter { NextStepReference.evaluate($0, faults: fault) != $0.expected }
            XCTAssertFalse(diffs.isEmpty, "Planted fault (\(label)) must fail shared fixture")
        }
    }

    @MainActor func testSharedLinksAreAllAllowedByDetailInline() throws {
        let data = try Data(contentsOf: sharedDir.appending(path: "links.json"))
        let fixture = try JSONDecoder().decode(LinksFixture.self, from: data)
        for item in fixture.cases {
            for link in item.links {
                let url = try XCTUnwrap(URL(string: link), "\(item.name): \(link)")
                XCTAssertTrue(DetailInline.allowed(url), "\(item.name): \(link)")
            }
        }
    }
}
