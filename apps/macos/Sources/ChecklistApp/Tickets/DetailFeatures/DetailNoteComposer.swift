import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

public struct DetailNoteComposer: View {
    let subject: NoteSubject
    let client: ChecklistClient
    let didSend: () -> Void
    @State private var showsFiles = false
    @State private var showsAttachmentPicker = false
    @State private var attachments: [OwnerNoteAttachment] = []

    public init(subject: NoteSubject, client: ChecklistClient, didSend: @escaping () -> Void) {
        self.subject = subject
        self.client = client
        self.didSend = didSend
    }

    public var body: some View {
        switch subject {
        case .ticket(let ticket):
            VStack(alignment: .leading, spacing: Spacing.control) {
                attachmentActions
                OwnerNoteView(subject: subject, client: client, attachments: attachments, didSend: didSend)
            }
            .sheet(isPresented: $showsFiles) {
                DetailAttachFilesView(ticket: ticket, client: client, didChange: didSend)
            }
            .sheet(isPresented: $showsAttachmentPicker) {
                DetailNoteAttachmentPicker(ticket: ticket, client: client, selected: $attachments)
            }
        case .triage(let id):
            DetailTriageComposer(id: id, client: client, didSend: didSend)
        }
    }

    private var attachmentActions: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            HStack {
                Button("Attach files to ticket…", systemImage: "paperclip") { showsFiles = true }
                Button("Include attachments in note…", systemImage: "link") { showsAttachmentPicker = true }
            }
            ForEach(attachments, content: selectedAttachment)
        }
        .padding([.top, .horizontal], Spacing.section)
    }

    private func selectedAttachment(_ item: OwnerNoteAttachment) -> some View {
        HStack {
            Text(item.title)
            Button("Remove " + item.title, systemImage: "xmark.circle") {
                attachments.removeAll { $0.id == item.id }
            }
            .labelStyle(.iconOnly)
            .buttonStyle(.borderless)
        }
    }

}
