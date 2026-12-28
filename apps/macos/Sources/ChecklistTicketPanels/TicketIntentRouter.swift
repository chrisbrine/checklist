import AppKit
import ChecklistTicketIntents
import Foundation
import Observation
import SwiftUI

package struct PresentedTicketForm: Identifiable {
    package let id = UUID()
    package let intent: TicketIntent
    package let view: AnyView
}

/// Navigation and window callbacks supplied by `ChecklistTicketPages`. None of them signs a server command.
@MainActor
package struct TicketRouterActions {
    package var openRequest: (TicketID, TicketID) -> Void = { _, _ in }
    package var openProject: (TicketID) -> Void = { _ in }
    package var openNativeSheet: (TicketID, NativeTicketSheet) -> Void = { _, _ in }
    package var openTicketFromMenu: (TicketID, TicketID) -> Void = { _, _ in }
    package var rowSheet: (RowMenuIntent, TicketRowMenuAction) -> AnyView? = { _, _ in nil }
    package var copyText: (String) -> Void = { value in
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(value, forType: .string)
    }
    package var savedView: (SavedViewIntent) -> Void = { _ in }

    package init() {}
}

/// Routes validated `TicketIntent` values to registered panel providers, the strip, or native navigation.
/// Enforces single-control mutual exclusion: while a panel, sheet, or row menu is open, new control requests are refused.
@MainActor @Observable
package final class TicketIntentRouter: TicketIntentSink {
    package static let fallbackNotice = "This action is unavailable. Refresh the page and try again."

    private let providers: [any TicketFormProvider]
    package let strip: (any TicketStripPort)?
    private let actions: TicketRouterActions
    private let clock: () -> TimeInterval

    package private(set) var activeForm: PresentedTicketForm?
    package private(set) var activeRowMenu: TicketRowMenuState?
    package var notice: String?

    package init(
        providers: [any TicketFormProvider] = [],
        strip: (any TicketStripPort)? = nil,
        actions: TicketRouterActions = .init(),
        clock: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }
    ) {
        self.providers = providers
        self.strip = strip
        self.actions = actions
        self.clock = clock
    }

    package var isPresentingControl: Bool { activeForm != nil || activeRowMenu != nil }

    package func dismissForm() { activeForm = nil }
    package func dismissRowMenu() { activeRowMenu = nil }

    package func receive(_ intent: TicketIntent) -> Bool {
        if let formKind = intent.formKind {
            return presentForm(intent, kind: formKind)
        }
        return handleNonForm(intent)
    }

    /// Processes a user click on the open native row menu; ignores premature choices within 400 ms of opening.
    @discardableResult
    package func chooseRowMenu(_ action: TicketRowMenuAction, at timestamp: TimeInterval? = nil) -> Bool {
        guard let menu = activeRowMenu else { return false }
        let now = timestamp ?? clock()
        guard menu.acceptsChoice(at: now) else { return false }
        activeRowMenu = nil
        switch action {
        case .open:
            actions.openTicketFromMenu(menu.intent.project, menu.intent.task)
        case .preview, .cleanup:
            guard let view = actions.rowSheet(menu.intent, action) else {
                notice = Self.fallbackNotice
                return false
            }
            activeForm = PresentedTicketForm(intent: .rowMenu(menu.intent), view: view)
        case .copyKey:
            actions.copyText(TicketPanelText.plain(menu.intent.key.rawValue))
        }
        return true
    }

    private func presentForm(_ intent: TicketIntent, kind: TicketFormKind) -> Bool {
        guard !isPresentingControl else { return false }
        notice = nil
        if case let .note(project, target) = intent, let strip {
            strip.focusNote(project: project, target: target)
            return true
        }
        guard let provider = providers.first(where: { $0.forms.contains(kind) }),
              let view = provider.form(for: intent, entry: .page, close: { [weak self] in self?.dismissForm() }) else {
            notice = Self.fallbackNotice
            return true
        }
        activeForm = PresentedTicketForm(intent: intent, view: view)
        return true
    }

    private func handleNonForm(_ intent: TicketIntent) -> Bool {
        switch intent {
        case .ticketSelection(let selection):
            strip?.select(selection)
            return true
        case .deselect:
            strip?.deselect()
            return true
        case .rowMenu(let menu):
            guard !isPresentingControl else { return false }
            activeRowMenu = TicketRowMenuState(intent: menu, openedAt: clock())
            return true
        case .openRequest(let project, let request):
            actions.openRequest(project, request)
            return true
        case .openProject(let project):
            actions.openProject(project)
            return true
        default:
            return handleWindowIntent(intent)
        }
    }

    private func handleWindowIntent(_ intent: TicketIntent) -> Bool {
        switch intent {
        case .nativeSheet(let project, let sheet):
            guard !isPresentingControl else { return false }
            actions.openNativeSheet(project, sheet)
            return true
        case .view:
            return true
        case .savedView(let request):
            actions.savedView(request)
            return true
        default:
            return false
        }
    }
}
