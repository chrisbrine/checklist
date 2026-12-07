import ChecklistMedia
import ChecklistTransport
import SwiftUI

struct ProjectWorkspace: View {
    let watcher: WatchModel
    let connectionLabel: String
    @Binding var mediaProject: OpaqueID?
    let openTicket: (WatchID) -> Void

    @State private var verifiedMedia: VerifiedProjectMedia?
    @State private var reader = UUID()

    var body: some View {
        VStack(spacing: Spacing.none) {
            if watcher.selectedProject != nil { tabs }
            if reviewingMedia, let configuration, let scope, let client = watcher.client {
                MediaWorkspace(project: scope.project.project, client: client, configuration: configuration,
                               sendChunk: { try await $0.send(using: client) }, openTicket: openTicket)
                    .id(scope)
            } else {
                WatchView(model: watcher, connectionLabel: connectionLabel)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .task(id: read) { await readMedia() }
        .onChange(of: watcher.navigation.current?.destination) { _, target in
            if target != nil { mediaProject = nil }
        }
    }

    private var tabs: some View {
        ProjectWorkspaceTabs(selected: watcher.tab, mediaSelected: reviewingMedia && configuration != nil,
                             allowsMedia: configuration != nil, chooseTab: chooseTab,
                             chooseMedia: { mediaProject = watcher.selectedProject?.project.opaqueID })
            .disabled(watcher.navigation.current != nil)
    }

    private func chooseTab(_ tab: WatchTab) {
        mediaProject = nil
        watcher.selectTab(tab)
    }

    private var scope: ProjectMediaScope? {
        guard watcher.status == .current, let client = watcher.client, let project = watcher.project else { return nil }
        return .init(client: ObjectIdentifier(client), project: project.id, grant: watcher.iconScopeRevision)
    }

    private var read: ProjectMediaRead? { scope.map { .init(scope: $0, revision: watcher.invalidationID) } }

    private var reviewingMedia: Bool { mediaProject != nil && mediaProject == watcher.selectedProject?.project.opaqueID }

    private var configuration: ProjectMediaConfiguration? {
        guard let verifiedMedia, verifiedMedia.scope == scope, verifiedMedia.configuration.isEnabled else { return nil }
        return verifiedMedia.configuration
    }

    private func readMedia() async {
        guard let read, let client = watcher.client else { return }
        do {
            let configuration = try await ProjectMediaConfiguration.read(
                project: read.scope.project.project, client: client, namespace: reader.uuidString
            )
            try Task.checkCancellation()
            guard self.read == read else { return }
            verifiedMedia = .init(scope: read.scope, configuration: configuration)
            if !configuration.isEnabled, reviewingMedia { mediaProject = nil }
        } catch {
            guard !Task.isCancelled, self.read == read else { return }
            verifiedMedia = nil
            if reviewingMedia { mediaProject = nil }
        }
    }
}

private struct ProjectMediaScope: Hashable {
    let client: ObjectIdentifier
    let project: WatchID
    let grant: Int
}

private struct ProjectMediaRead: Equatable {
    let scope: ProjectMediaScope
    let revision: UUID
}

private struct VerifiedProjectMedia {
    let scope: ProjectMediaScope
    let configuration: ProjectMediaConfiguration
}

struct ProjectWorkspaceTabs: View {
    let selected: WatchTab
    let mediaSelected: Bool
    let allowsMedia: Bool
    let chooseTab: (WatchTab) -> Void
    let chooseMedia: () -> Void

    var body: some View {
        VStack(spacing: Spacing.none) {
            bar
            Divider()
        }
    }

    private var bar: some View {
        HStack(spacing: Spacing.tight) {
            ForEach(WatchTab.allCases, id: \.self) { tab in
                button(tab.rawValue, selected: !mediaSelected && tab == selected) { chooseTab(tab) }
            }
            if allowsMedia { button("Media review", selected: mediaSelected, action: chooseMedia) }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, Spacing.section)
    }

    private func button(_ title: String, selected: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title).checklistFont(.bodyStrong)
                .foregroundStyle(selected ? Color.checklistAccentText : Color.checklistSecondaryText)
                .padding(.horizontal, Spacing.group)
                .padding(.vertical, Spacing.control)
                .overlay(alignment: .bottom) {
                    if selected { Rectangle().fill(Color.checklistAccent).frame(height: 2) }
                }
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .accessibilityIdentifier("projectTab-\(title)")
    }
}
