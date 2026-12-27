import SwiftUI

/// How a sheet or panel was opened. Page-opened controls never fire on appear and require a guarded press.
package enum CommitEntry: Equatable, Sendable {
    case native
    case page
}

extension EnvironmentValues {
    @Entry package var commitEntry = CommitEntry.native
    @Entry package var commitGuard: StripGuard?
}

/// The button of a sheet or panel that signs, previews or hands out.
/// With `entry: .page` it wraps `DecisionButton` (`HostButton`) behind `StripGuard`:
/// 400 ms of rest, all keys and buttons released, and one fresh press.
package struct CommitButton: View {
    private let title: String
    private let key: String
    private let entry: CommitEntry?
    private let primary: Bool
    private let destructive: Bool
    private let enabled: Bool
    private let action: () -> Void

    @Environment(\.commitEntry) private var inheritedEntry
    @Environment(\.commitGuard) private var inheritedGuard
    @AppStorage("checklist.textScale") private var textScale = 1.0
    @State private var localGuard = StripGuard()

    package init(
        _ title: String,
        key: String? = nil,
        entry: CommitEntry? = nil,
        style: (primary: Bool, destructive: Bool, enabled: Bool) = (false, false, true),
        action: @escaping () -> Void
    ) {
        self.title = title
        self.key = key ?? title
        self.entry = entry
        self.primary = style.primary
        self.destructive = style.destructive
        self.enabled = style.enabled
        self.action = action
    }

    private var activeEntry: CommitEntry { entry ?? inheritedEntry }
    private var activeGuard: StripGuard { inheritedGuard ?? localGuard }

    package var body: some View {
        if activeEntry == .page {
            guardedButton
        } else {
            nativeButton
        }
    }

    @ViewBuilder
    private var guardedButton: some View {
        let button = HostButton(
            gate: activeGuard,
            key: key,
            title: title,
            style: (primary, enabled),
            activate: action
        )
        .label(title, scale: textScale)
        if inheritedGuard == nil {
            button
                .background(StripSurface(gate: localGuard))
                .onAppear { localGuard.current = { true } }
        } else {
            button
        }
    }

    @ViewBuilder
    private var nativeButton: some View {
        let button = Button(title, role: destructive ? .destructive : nil, action: action)
            .disabled(!enabled)
        if primary {
            button.buttonStyle(.borderedProminent)
        } else {
            button
        }
    }
}
