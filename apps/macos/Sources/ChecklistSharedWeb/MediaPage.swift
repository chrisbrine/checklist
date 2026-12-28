import ChecklistMedia
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct MediaPage: View {
    let watcher: WatchModel
    let client: ChecklistClient
    let configuration: ProjectMediaConfiguration
    let preference: PagePreference?
    let events: DesktopEvents?
    let openTicket: (WatchID) -> Void
    let native: MediaWorkspace
    @Environment(\.mediaReviewLink) private var link
    @State private var selection: MediaReviewLink?
    @State private var nativeTake: String?
    @State private var roundType: String?
    @State private var strip = StripSession()
    @State private var commands = PageCommands()
    @State private var sheet: MediaSheet?
    @FocusState private var findFocus: Bool

    package init(watcher: WatchModel, configuration: ProjectMediaConfiguration,
                 host: (ChecklistClient, PagePreference?, DesktopEvents?), openTicket: @escaping (WatchID) -> Void,
                 native: () -> MediaWorkspace) {
        self.watcher = watcher
        self.configuration = configuration
        (client, preference, events) = host
        self.openTicket = openTicket
        self.native = native()
    }

    private var shared: Bool { preference?.shared == true && events != nil && watcher.project != nil }

    package var body: some View {
        VStack(spacing: 0) {
            if let reason = preference?.reason {
                Text(reason).foregroundStyle(.secondary).padding(8).accessibilityAddTraits(.isStaticText)
            }
            // Mount only the active page so Shared carries no hidden native view tree or duplicate reads.
            // MediaRoundDesk and the owner journal keep drafts and in-flight work across switches.
            if shared, let preference, let events, let row = watcher.project {
                sharedView(row, preference: preference, events: events).id(row.id.project.opaqueID)
            } else {
                native.environment(\.mediaReviewLink, selection ?? link)
                    .onPreferenceChange(CurrentMediaTake.self) { nativeTake = $0 }
            }
        }
        .onChange(of: link) { _, value in selection = value }
    }

    private func dismissSheet() { sheet = nil }
    private func showTicket(_ id: WatchID) { sheet = nil; openTicket(id) }

    private var findBar: some View {
        HStack {
            TextField("Find on page", text: $commands.query)
                .focused($findFocus).onSubmit(commands.next).onAppear { findFocus = true }
            Button("Next", action: commands.next)
            Button("Done") { commands.finding = false }.keyboardShortcut(.cancelAction)
        }.padding(6)
    }

    private func reviewTypePicker(_ id: String) -> some View {
        Picker("Review type", selection: Binding(get: { id }, set: { roundType = $0 })) {
            ForEach(configuration.roundTypes, id: \.id) { Text($0.title).tag($0.id) }
        }.padding()
    }

    @ViewBuilder private func newRound(project: String) -> some View {
        let types = configuration.roundTypes
        let current = types.first { $0.id == roundType } ?? types.first
        VStack {
            if let current {
                reviewTypePicker(current.id)
                configuration.newRound(current.id, project: project, client: client) { sheet = nil; watcher.refresh() }
                    .id(current.id)
            } else {
                Text("No review types are available.")
                Button("Done", action: dismissSheet)
            }
        }
    }

    private func registry(_ row: WatchRow, preference: PagePreference) -> PageRegistry {
        let pages = PageRegistry(), project = PageProject(id: row.id.project, name: row.title)
        pages.register("media") { _ in
            let media = MediaSurface(project: project, selection: nativeTake ?? (selection ?? link)?.take ?? "")
            connect(media, preference: preference)
            return media
        }
        return pages
    }

    private func present(_ choice: MediaSheet) { if sheet == nil { sheet = choice } }

    private func connect(_ media: MediaSurface, preference: PagePreference) {
        media.select = { selection = MediaReviewLink(take: $0, round: $1) }
        media.showNative = { preference.shared = false }
        media.sheet = { [weak strip] choice in
            if case .inspect(let originals) = choice, strip?.inspect(originals) == true { return }
            present(choice)
        }
        media.proposal = { [weak strip] in strip?.propose($0, client: client) }
        media.strip = strip
        strip.present = { present($0) }
    }

    private func sharedView(_ row: WatchRow, preference: PagePreference, events: DesktopEvents) -> some View {
        VStack(spacing: 0) {
            if commands.finding { findBar }
            SharedPage("media", in: registry(row, preference: preference), projects: [.init(id: row.id.project, name: row.title)],
                       host: (client, events), window: (preference, commands))
            DecisionStrip(session: strip).fixedSize(horizontal: false, vertical: true)
        }
        .focusedSceneValue(\.sharedPage, commands)
        .sheet(item: $sheet) { choice in
            switch choice {
            case .reviewTypes:
                VStack {
                    MediaProjectSettings(project: row.id.project, client: client, writable: row.value["archived"].bool != true,
                                         openTicket: showTicket, changed: watcher.refresh)
                    Button("Done", action: dismissSheet).keyboardShortcut(.cancelAction)
                }.padding().frame(width: 640, height: 500)
                .administration(.reviewTypes, client: client, project: row.id.project, sheet: true, changed: commands.refresh)
            case .newRound:
                newRound(project: row.id.project)
                    .administration(.newRound(roundType), client: client, project: row.id.project, sheet: true, changed: commands.refresh)
            case .round(let action, let round, let item):
                DesktopRoundForm(workspace: native, option: action, round: round, item: item, result: strip.card?.selection.result) {
                    sheet = nil
                    watcher.refresh()
                    commands.refresh()
                }
                .administration(.round(action, round, item), client: client, project: row.id.project, sheet: true, changed: commands.refresh)
            case .inspect(let targets): DesktopInspection(targets: targets, client: client, done: dismissSheet)
            }
        }
    }
}
