import SwiftUI

struct WorkspaceSidebar: View {
    let watcher: WatchModel
    let destination: WorkspaceDestination
    let inboxCount: Int?
    let connectionLabel: String
    let select: (WorkspaceDestination, WatchID?) -> Void
    @Environment(\.projectIconReaders) private var iconReaders
    @Environment(\.workspaceRoutes) private var routes
    @State private var showArchivedProjects = false

    var body: some View {
        VStack(spacing: Spacing.none) {
            brand
            List {
                navigation("Overview", symbol: "rectangle.grid.2x2", to: .overview)
                navigation("All Tickets", symbol: ChecklistSymbol.allTickets, to: .tickets)
                navigation("Needs You", symbol: ChecklistSymbol.needsYou, to: .needsYou, count: inboxCount)
                navigation("Agents", symbol: ChecklistSymbol.agents, to: .agents)
                navigation("Activity", symbol: "clock.arrow.circlepath", to: .activity)
                if watcher.selectedProject != nil {
                    navigation("Media", symbol: "photo.on.rectangle.angled", to: .media)
                }
                projectSection
            }
            .listStyle(.sidebar)
            .scrollContentBackground(.hidden)
            footer
        }
        .background(.bar)
    }

    private var projectSection: some View {
        Section {
            load(watcher.projects) { projectRows($0) }
        } header: {
            Text("Projects").checklistFont(.captionEmphasis).foregroundStyle(Color.checklistSecondaryText)
        }
    }

    @ViewBuilder
    private func projectRows(_ projects: [WatchRow]) -> some View {
        if projects.isEmpty { Text("No projects").foregroundStyle(Color.checklistSecondaryText) }
        ForEach(projects.filter { $0.value["archived"].bool != true }) { projectRow($0) }
        archivedProjects(projects.filter { $0.value["archived"].bool == true })
    }

    private var brand: some View {
        HStack(spacing: Spacing.small) {
            Image(systemName: ChecklistSymbol.brand).foregroundStyle(Color.checklistAccentText)
                .accessibilityHidden(true)
            Text("Checklist").lineLimit(1).minimumScaleFactor(0.5)
            Spacer()
        }
        .checklistFont(.title)
        .padding(.horizontal, Spacing.section)
        .padding(.top, Spacing.page)
        .padding(.bottom, Spacing.section)
    }

    private func navigation(_ title: String, symbol: String, to page: WorkspaceDestination,
                            count: Int? = nil) -> some View {
        let selected = destination == page && (page != .tickets || watcher.selectedProject == nil)
        return sidebarRow(title, selected: selected, count: count, action: { select(page, nil) }) {
            Image(systemName: symbol).frame(width: 20).accessibilityHidden(true)
        }
    }

    private func projectRow(_ project: WatchRow) -> some View {
        let isSelected = destination == .tickets && watcher.selectedProject == project.id
        return sidebarRow(project.title, selected: isSelected, action: { select(.tickets, project.id) }) {
            RemoteProjectIcon(project: project, reader: iconReaders[project.id.project.opaqueID])
        }
        .foregroundStyle(project.value["archived"].bool == true ? Color.checklistSecondaryText : .primary)
        .help(project.title)
        .contextMenu {
            Button("Project Settings") { routes.open(.projectSettings(project.id)) }
            Button("Media") { select(.media, project.id) }
        }
    }

    @ViewBuilder
    private func archivedProjects(_ projects: [WatchRow]) -> some View {
        if !projects.isEmpty {
            DisclosureGroup("Archived projects (\(projects.count))", isExpanded: $showArchivedProjects) {
                ForEach(projects) { projectRow($0) }
            }
            .checklistFont(.body)
            .foregroundStyle(Color.checklistSecondaryText)
            .accessibilityIdentifier("archivedProjects")
        }
    }

    private func sidebarRow<Icon: View>(_ title: String, selected: Bool, count: Int? = nil,
                                        action: @escaping () -> Void, @ViewBuilder icon: () -> Icon) -> some View {
        Button(action: action) {
            HStack(spacing: Spacing.row) {
                icon()
                Text(title).lineLimit(1)
                Spacer(minLength: 0)
                if let count, count > 0 {
                    Text(count.formatted()).checklistFont(.captionStrong)
                        .foregroundStyle(.white)
                        .padding(.horizontal, Spacing.compact)
                        .padding(.vertical, Spacing.tight)
                        .background(.orange, in: Capsule())
                }
            }
            .checklistFont(.body)
            .padding(.vertical, Spacing.compact)
            .padding(.horizontal, Spacing.tight)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .listRowBackground(selected ? ChecklistSelection.sidebar : Color.clear)
    }

    private var footer: some View {
        VStack(spacing: Spacing.control) {
            Divider()
            HStack(spacing: Spacing.small) {
                Circle().fill(watcher.status == .current ? Color.checklistAccentText : .orange)
                    .frame(width: 7, height: 7).accessibilityHidden(true)
                Text(connectionLabel).checklistFont(.caption).fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 0)
                Button("Refresh service", systemImage: "arrow.clockwise", action: watcher.refresh)
                    .disabled(!watcher.canRefresh)
                Button("Checklist Settings", systemImage: "gearshape", action: openSettings)
            }
            .labelStyle(.iconOnly)
            .buttonStyle(.borderless)
        }
        .padding(.horizontal, Spacing.section)
        .padding(.bottom, Spacing.group)
        .accessibilityIdentifier("sidebarServiceFooter")
    }

    private func openSettings() { routes.open(.settings) }
}
