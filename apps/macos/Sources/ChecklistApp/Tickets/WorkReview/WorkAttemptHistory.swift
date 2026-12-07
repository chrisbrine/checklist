import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct WorkHealthView: View {
    let health: WatchValue

    var body: some View {
        if !health.fields.isEmpty {
            section("Work health") {
                Label((health["state"].string ?? "unknown").workLabel,
                      systemImage: health["attention"].bool == true ? "exclamationmark.circle" : "heart.text.square")
                WorkRecordFacts(value: health, keys: [
                    "session_state", "last_seen", "last_progress_at", "next_check_at", "deadline", "delivery_state",
                ])
                WorkRecordFacts(value: health["current_target"], keys: ["kind", "phase", "session_id", "id"])
                if health["reported_wait_overdue"].bool == true {
                    Text("Reported wait is overdue.").foregroundStyle(.orange).checklistFont(.caption)
                }
                if health["response_without_new_progress"].bool == true {
                    Text("The handler replied. No new substantive progress was recorded.")
                        .foregroundStyle(.orange).checklistFont(.caption)
                }
                waits
            }
        }
    }

    private var waits: some View {
        ForEach(Array(health["known_waits"].array.enumerated()), id: \.offset) { _, wait in
            WorkRecordFacts(value: wait, keys: ["kind", "reason", "since"])
        }
    }
}

struct WorkAttemptHistory: View {
    let snapshot: WorkReviewSnapshot
    let state: WorkReviewState
    let read: WorkReviewRead

    var body: some View {
        section("Work sessions and checkpoints") {
            if let attempt = snapshot.activeAttempt {
                LabeledContent("Current attempt", value: attempt).checklistFont(.caption)
            }
            if let issue = state.historyError {
                Text(issue).foregroundStyle(.secondary)
                Button("Retry work history") { requestPage(more: false) }
            }
            attachedSessions
            attemptRecords
            eventHistory
            if state.timeline.next != nil {
                Button("Load more work history") { requestPage(more: true) }.disabled(state.loadingHistory)
            }
            if state.loadingHistory { ProgressView().controlSize(.small) }
        }
    }

    @ViewBuilder private var attachedSessions: some View {
        if let issue = state.sessionError {
            Text("Attached sessions: " + issue).checklistFont(.caption).foregroundStyle(.secondary)
        } else if !state.sessions.isEmpty {
            DisclosureGroup("Attached sessions") {
                ForEach(state.sessions) { session in
                    WorkRecordFacts(value: session.raw, keys: ["label", "provider", "state", "last_seen", "id"])
                }
            }
        }
    }

    private var attemptRecords: some View {
        ForEach(snapshot.rows("attempts").compactMap(WorkReviewRecord.init)) { row in
            DisclosureGroup(attemptName(row)) {
                WorkRecordFacts(value: row.raw, keys: [
                    "phase", "state", "session_id", "principal", "started_at", "ended_at",
                    "last_checkpoint", "progress", "reason", "final_report",
                ])
                checkpoints(attempt: row.id)
            }
        }
    }

    private func attemptName(_ attempt: WorkReviewRecord) -> String {
        [attempt.raw.text("holder", "session_label", "provider"), attempt.raw.text("phase", "state")?.workLabel,
         attempt.id == snapshot.activeAttempt.opaqueID ? "Current" : nil]
            .compactMap { $0 }.joined(separator: " · ").withFallback(attempt.id.rawValue)
    }

    private func checkpoints(attempt: OpaqueID) -> some View {
        ForEach(snapshot.rows("checkpoints").compactMap(WorkReviewRecord.init).filter {
            ($0.raw["attempt_id"].string ?? $0.raw["parent_id"].string).opaqueID == attempt
        }) { checkpoint in
            WorkRecordFacts(value: checkpoint.raw, keys: ["created_at", "progress", "waiting_for_resource"])
        }
    }

    private var eventHistory: some View {
        ForEach(state.timeline.attemptEvents.reversed()) { event in
            DisclosureGroup(event.raw["kind"].string?.workLabel ?? "Work event") {
                WorkRecordFacts(value: event.raw, keys: [
                    "occurred_at", "actor", "attempt_id", "phase", "reason", "progress", "manifest_id",
                ])
            }
        }
    }

    private func requestPage(more: Bool) { Task { await state.history(using: read, more: more) } }
}

struct WorkRecordFacts: View {
    let value: WatchValue
    let keys: [String]

    var body: some View {
        ForEach(keys, id: \.self) { key in
            if let fact = value[key].display {
                LabeledContent(key.workLabel, value: fact).checklistFont(.caption).textSelection(.enabled)
            }
        }
    }
}

private extension String {
    func withFallback(_ fallback: String) -> String { isEmpty ? fallback : self }
}
