import ChecklistTransport
import Foundation

extension DesktopHost {
    typealias Reply = @MainActor @Sendable (Any?, String?) -> Void

    /// One native button can answer just the request that put it on this page.
    func confirm(_ request: DesktopRequest, asking asked: PageRequest, reply: @escaping Reply) throws {
        guard offer == nil else { throw WatchIssue.denied }
        let epoch = scope.epoch
        offer = (request.number, reply)
        surface.offer(asked) { [weak self] result in
            guard let self, let waiting = self.offer, waiting.number == request.number else { return }
            offer = nil
            guard let result, !closed, view == asked.view, scope.epoch == epoch, scope.allows(asked)
            else { return waiting.reply(nil, "Request refused") }
            finish(request, result, reply: waiting.reply)
        }
    }

    func cancelOffer() {
        let waiting = offer
        offer = nil
        waiting?.reply(nil, "Request refused")
    }

    func finish(_ request: DesktopRequest, _ result: Wire, reply: Reply) {
        var result = result
        result["view"] = view.uuidString
        result["version"] = "1"
        result["number"] = String(request.number)
        trace(result)
        reply(result, nil)
    }

    /// The window shows other projects now. One that ended here cannot come back with an older list.
    func follow(_ projects: [PageProject]) {
        if surface.installationOnly { if !projects.isEmpty { fail(.projects) }; return }
        let before = scope.ids
        guard !closed, scope.replace(with: projects) else { return }
        cancelOffer()
        guard !scope.overflows(projects) else { return fail(.scope) }
        guard scope.ids == before, let first = scope.projects.first else { return adopt(lost: !before.isSubset(of: scope.ids)) }
        surface.scope(to: scope.projects)
        stream.publish("project", id: "*", in: first.id, ["projects"])
    }

    /// Access to one project ended, or to all of them.
    func end(_ project: String?) {
        guard !closed else { return }
        guard let project else { return fail(.revoked) }
        if scope.end(project) { adopt(lost: true) }
    }

    private func adopt(lost: Bool) {
        cancelOffer()
        guard !scope.projects.isEmpty else { return fail(.revoked) }
        surface.scope(to: scope.projects)
        if lost {
            page?.alphaValue = 0
            scheme.files.invalidate()
            pending.values.forEach { if $0.scoped { $0.task.cancel() } }
            place = ""
            keep("")
            if ready { expect(within: .seconds(15)) }
        }
        stream.restart(lost: lost)
    }

    func perform(_ action: PageRequest) async throws -> Wire {
        let reply = try await surface.perform(action)
        guard scope.allows(action) else { throw WatchIssue.stale }
        return reply
    }

    func keepPlace(_ request: DesktopRequest) {
        let note = request.text("place")
        guard request.number > placed, let value = try? JSONDecoder().decode(WatchValue.self, from: Data(note.utf8)),
              let kept = surface.kept(of: PageValue(value)) else { return }
        placed = request.number
        keep(kept)
    }
}
