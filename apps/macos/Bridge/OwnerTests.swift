import AppKit
import Carbon.HIToolbox
import CryptoKit
import Foundation
import Quartz

@main enum OwnerTests {
    static let origin = "https://owner.invalid"
    static let id = UUID().uuidString.lowercased()
    static let pin = Installation(origin: origin, serverID: id, incarnation: id, authorityEpoch: "72")

    static func rejected(_ operation: () throws -> Void) {
        do { try operation(); fatalError("Unexpected owner-store acceptance") }
        catch {}
    }

    @MainActor static func main() throws {
        precondition(Export.allowed("Checklist-export-\(id).tar"))
        precondition(Export.allowed("Checklist-backup-receipt.json"))
        precondition(Export.allowed("Checklist-project.json"))
        precondition(!Export.allowed("../Checklist-project.json"))
        precondition(!Export.allowed("Checklist-export-../../secret.tar"))
        precondition(!Export.allowed("Checklist-export-\(id).app"))
        let root = URL(filePath: CommandLine.arguments[1]).appending(path: "test-owner")
        try checkCapture(in: root.deletingLastPathComponent())
        try checkDownload()
        try checkAppKit(in: root.deletingLastPathComponent())
        let store = PrivateFileStore(root: root, bundleID: "org.checklist.test")
        let pinKey = "pin:" + origin
        let encoded = try JSONEncoder().encode(pin)
        try store.write(encoded, to: pinKey)
        rejected { _ = try Owner(store: store, origin: origin) }
        let record = try fixture()
        try store.write(record, to: pin.account)
        let owner = try Owner(store: store, origin: origin)
        try checkJournal(owner)
        try checkLegacy(owner)
        precondition(owner.device.binding.refresh == "first")
        rejected { _ = try owner.device.signer() }
        rejected { _ = try Owner(store: store, origin: "https://elsewhere.invalid") }
        rejected { _ = try Owner(store: .init(root: root, bundleID: "other"), origin: origin) }
        try owner.replaceRefresh(nil, expected: "first")
        rejected { try owner.replaceRefresh("lost", expected: "first") }
        try owner.replaceRefresh("second", expected: nil)
        let read = try Owner(store: store, origin: origin)
        precondition(read.device.binding.refresh == "second")
        let data = try store.read(pin.account)!
        let fields = try JSONSerialization.jsonObject(with: data) as? [String: Any]
        precondition(fields?["unknown"] as? String == "preserved")
        try checkReplacement(store, pin, read)
        let changed = Installation(origin: origin, serverID: id, incarnation: id, authorityEpoch: "73")
        try store.write(JSONEncoder().encode(changed), to: pinKey)
        rejected { try read.replaceRefresh("lost", expected: "second") }
        try store.write(record, to: changed.account)
        rejected { _ = try Owner(store: store, origin: origin) }
        print("Owner store passed pin, scope, bundle, invalid key, rotation, stale update and rollback checks")
    }

    @MainActor static func checkDownload() throws {
        _ = NSApplication.shared
        let data = Data([0, 1, 255, 127, 128, 0])
        let path = "/v1/web/projects/p1_78/tickets/t/attachments/a/original?object_version=2&sha256=" +
            data.sha256 + "&download=1"
        precondition(MacWindow.digest(path) == data.sha256)
        for invalid in [path + "#part", path + "&download=1", path.replacingOccurrences(of: "=2", with: "=0"),
                        path.replacingOccurrences(of: data.sha256, with: "bad")] {
            precondition(MacWindow.digest(invalid) == nil)
        }
        let preview = Preview()
        try preview.probe(["status": 200, "bytes_base64": data.base64EncodedString()], digest: data.sha256)
        precondition(preview.releases == 2)
        precondition(checklistPreviewFixture() == 1)
        let missing: [[String: Any]] = [
            ["status": 200, "body": data.base64EncodedString()],
            ["status": 206, "bytes_base64": data.base64EncodedString()],
            ["status": 200, "bytes_base64": "%%%"],
            ["status": 200, "bytes_base64": Data(data.dropLast()).base64EncodedString()]
        ]
        for reply in missing {
            rejected { try preview.present(reply, digest: data.sha256, save: false) }
        }
        print("Binary Quick Look and Save As verified. Partial, JSON, malformed and altered data refused.")
    }

    @MainActor static func checkAppKit(in folder: URL) throws {
        let app = NSApplication.shared
        let controller = MacWindow.shared
        Menu.install(controller)
        let file = app.mainMenu?.item(withTitle: "File")?.submenu
        precondition(file?.item(withTitle: "New Ticket…")?.target === controller)
        precondition(file?.item(withTitle: "New Project…")?.representedObject as? String == "project")
        let navigate = app.mainMenu?.item(withTitle: "Navigate")?.submenu
        precondition(navigate?.items.compactMap { $0.representedObject as? String }
            == ["overview", "inbox", "switch", "search"])
        precondition(controller.captureMenu().items.map(\.title) == [
            "New Ticket…", "New Ticket from Clipboard…", "Open Checklist", "Quit Checklist"
        ])
        // Reserve a different key from the running app. Do not send keystrokes.
        let key = QuickCaptureShortcut(keyCode: UInt32(kVK_F19),
            modifiers: UInt32(controlKey | optionKey | shiftKey | cmdKey), label: "F19")
        guard let shortcut = RegisteredCaptureShortcut(key, action: {}) else { throw ClientError.credentialMismatch }
        shortcut.unregister()
        controller.updateBadge(100)
        precondition(app.dockTile.badgeLabel == "99+")
        controller.updateBadge(0)
        precondition(app.dockTile.badgeLabel?.isEmpty != false)
        let fileURL = folder.appending(path: "preview.txt")
        try Data("Checklist".utf8).write(to: fileURL, options: .withoutOverwriting)
        let view = Preview.view(file: fileURL, frame: NSRect(x: 0, y: 0, width: 160, height: 100))
        precondition((view.previewItem as? NSURL) == fileURL as NSURL)
        view.previewItem = nil
        print("AppKit menus, Carbon registration, Dock badge and Quick Look preview item passed")
    }

    static func checkReplacement(_ store: PrivateFileStore, _ pin: Installation, _ old: Owner) throws {
        let oldJournal = try old.legacyJournal()
        let data = try fixture(incomplete: true)
        try store.write(data, to: pin.account)
        rejected { _ = try Owner(store: store, origin: origin) }
        let setup = Provisioning(store: store, origin: origin)
        try setup.reset()
        let pending = try setup.perform(8, data: Data())
        let previous = try store.read("previous-owner:" + data.sha256)
        let unchanged = try store.read(pin.account)
        precondition(!pending.isEmpty && previous == data && unchanged == data)
        try store.write(data + Data([32]), to: pin.account)
        rejected { _ = try setup.perform(8, data: Data()) }
        try store.write(data, to: pin.account)
        let retry = Provisioning(store: store, origin: origin)
        let retried = try retry.perform(8, data: Data())
        precondition(retried == pending)
        let scope = Device.Scope(origin: origin, serverID: id, incarnation: id, authorityEpoch: "72",
                                 issuer: UUID().uuidString.lowercased(), issuerGeneration: "2")
        let json = try JSONSerialization.jsonObject(with: JSONEncoder().encode(scope))
        let input = try JSONSerialization.data(withJSONObject: [
            "scope": json, "refresh": "fixture", "publicKey": pending.base64EncodedString(),
        ])
        _ = try retry.perform(11, data: input)
        let paired = try Owner(store: store, origin: origin)
        let publicKey = try paired.device.signer().publicKey.x963Representation
        let relaunched = Provisioning(store: store, origin: origin)
        let active = try relaunched.perform(8, data: Data())
        let retained = try old.legacyJournal()
        let isolated = try paired.legacyJournal()
        precondition(retained != nil && oldJournal == retained && isolated == nil)
        let fingerprint = Data(SHA256.hash(data: publicKey))
        rejected { _ = try paired.journalKey(fingerprint: fingerprint, create: false) }
        print("Missing sealedReference reset, changed predecessor refusal, retry, approval, journal isolation and relaunch passed")
        precondition(publicKey == pending && active.isEmpty)
        print("Lost hardware key reset preserved the old record and re-paired with Secure Enclave")
    }

    static func checkLegacy(_ owner: Owner) throws {
        let fields = [origin, id, id, "72", id, "1"]
        let account = "journal:" + Data(fields.joined(separator: "\n").utf8).sha256
        let missing = try owner.legacyJournal()
        precondition(missing == nil)
        let payload = try Owner.fixtureJournal()
        try owner.store.write(payload, to: account)
        let original = try owner.legacyJournal()
        let readBack = try owner.store.read(account)
        precondition(original == payload && readBack == payload)
        print("Legacy journal scope, missing source and unchanged pending command and draft passed")
    }

    static func checkJournal(_ owner: Owner) throws {
        let fingerprint = Data(SHA256.hash(data: owner.device.key.publicKey))
        rejected { _ = try owner.journalKey(fingerprint: fingerprint, create: false) }
        rejected { _ = try owner.journalKey(fingerprint: Data(), create: true) }
        let first = try owner.journalKey(fingerprint: fingerprint, create: true)
        let second = try owner.journalKey(fingerprint: fingerprint, create: false)
        precondition(first.count == 32 && first == second)
    }

    static func checkCapture(in folder: URL) throws {
        let file = folder.appending(path: "example.bin")
        let link = folder.appending(path: "example-link")
        let data = Data([0, 1, 255])
        try data.write(to: file, options: .withoutOverwriting)
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: file)
        let rows = try CaptureFiles.read([file.path])
        precondition(rows == [["name": "example.bin", "bytes": data.base64EncodedString()]])
        rejected { _ = try CaptureFiles.read([folder.path]) }
        rejected { _ = try CaptureFiles.read([link.path]) }
        let large = folder.appending(path: "large.bin")
        try Data(count: 2 * 1024 * 1024 + 1).write(to: large, options: .withoutOverwriting)
        rejected { _ = try CaptureFiles.read([large.path]) }
        print("Finder capture passed byte preservation, name, directory, symlink and size checks")
    }

    static func fixture(incomplete: Bool = false) throws -> Data {
        let scope = Device.Scope(origin: origin, serverID: id, incarnation: id, authorityEpoch: "72",
                                 issuer: id, issuerGeneration: "1")
        let fields = try JSONSerialization.jsonObject(with: JSONEncoder().encode(scope))
        return try JSONSerialization.data(withJSONObject: [
            "key": incomplete ? ["publicKey": "AA=="] : ["publicKey": "AA==", "sealedReference": "AA=="],
            "binding": ["scope": fields, "refresh": "first"], "unknown": "preserved",
        ])
    }
}
