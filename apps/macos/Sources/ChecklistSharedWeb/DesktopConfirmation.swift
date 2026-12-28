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
}
