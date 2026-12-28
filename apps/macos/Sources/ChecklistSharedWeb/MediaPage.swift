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
    @Environment(\.mediaReviewLink) private var link
    @State private var destination: MediaReviewLink?
    @State private var resolved: MediaReviewLink?
    @State private var notice: String?
    @State private var ticketOffer: (() -> Void)?
    @State private var strip = StripSession()
    @State private var commands = PageCommands()
    @State private var sheet: MediaSheet?
    @FocusState private var findFocus: Bool

    package init(watcher: WatchModel, configuration: ProjectMediaConfiguration,
                 host: (ChecklistClient, PagePreference?, DesktopEvents?)) {
        self.watcher = watcher
        self.configuration = configuration
        (client, preference, events) = host
    }

    package var body: some View {
        if let preference, let events, let row = watcher.project {
            VStack(spacing: 0) {
                if let message = notice ?? configuration.waitingIssue {
                    Text(message).foregroundStyle(.secondary).padding(8)
                }
                if resolved == link {
                    sharedView(row, preference: preference, events: events).id(link)
                } else {
                    ProgressView("Opening Media review…")
                }
            }
            .id(row.id.project.opaqueID)
            .task(id: link) { await resolve(link, project: row.id.project) }
        } else {
            ContentUnavailableView("Media review unavailable", systemImage: "photo",
                                   description: Text("Reconnect and select a project to see its reviews."))
        }
    }

    /// A second press on the same alert starts a new visit. A normal tab visit needs no extra read.
    private func resolve(_ alert: MediaReviewLink?, project: String) async {
        notice = nil
        destination = nil
        guard let alert else { resolved = nil; return }
        if alert.round != nil { destination = alert; resolved = alert; return }
        do {
            let found = try await configuration.destination(for: alert, project: project, client: client)
            try Task.checkCancellation()
            (destination, notice) = (found.link, found.notice)
        } catch {
            guard !Task.isCancelled else { return }
            notice = "Could not open the take from this alert."
        }
        resolved = alert
    }

    private func dismissSheet() { sheet = nil }

    private var findBar: some View {
        HStack {
            TextField("Find on page", text: $commands.query)
                .focused($findFocus).onSubmit(commands.next).onAppear { findFocus = true }
            Button("Next", action: commands.next)
            Button("Done") { commands.finding = false }.keyboardShortcut(.cancelAction)
        }.padding(6)
    }

    private func registry(_ row: WatchRow) -> PageRegistry {
        let pages = PageRegistry(), project = PageProject(id: row.id.project, name: row.title)
        pages.register("media") { _ in
            let media = MediaSurface(project: project, selection: destination?.take ?? link?.take ?? "", round: destination?.round)
            connect(media)
            return media
        }
        return pages
    }

    private func present(_ choice: MediaSheet) { if sheet == nil { sheet = choice } }

    private func connect(_ media: MediaSurface) {
        media.openTicket = { id in watcher.open(.ticket(id), from: .search) }
        media.confirmTicket = { ticketOffer = $0 }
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
            SharedPage("media", in: registry(row), projects: [.init(id: row.id.project, name: row.title)],
                       host: (client, events), window: (preference, commands))
            DecisionStrip(session: strip).fixedSize(horizontal: false, vertical: true)
        }
        .focusedSceneValue(\.sharedPage, commands)
        .alert("Open this ticket?", isPresented: Binding(get: { ticketOffer != nil }, set: { if !$0 { ticketOffer = nil } })) {
            Button("Open") { ticketOffer?() }
            Button("Cancel", role: .cancel) {}
        }
        .sheet(item: $sheet) { choice in
            switch choice {
            case .reviewTypes: administration(.reviewTypes, row)
            case .newRound: administration(.newRound(nil), row)
            case .round(let action, let round, let item): administration(.round(action, round, item), row)
            case .inspect(let targets): DesktopInspection(targets: targets, client: client, done: dismissSheet)
            }
        }
    }

    private func administration(_ place: AdministrationPlace, _ row: WatchRow) -> some View {
        AdministrationView(place, client: client, project: row.id.project, sheet: true) {
            watcher.refresh()
            commands.refresh()
        }
    }
}
