import ChecklistTransport
import CryptoKit
import Foundation

struct AlertNotificationRoute: Codable, Equatable, Sendable {
    let installation: String
    let project: String
    let id: String
    let kind: DesktopAlertSignal.Kind
    let target: StorageLink

    init(installation: String, signal: DesktopAlertSignal) {
        self.installation = installation
        project = signal.project
        id = signal.id
        kind = signal.kind
        target = signal.target
    }

    var identifier: String {
        Self.identifier(project: project, id: id, kind: kind, installation: installation)
    }

    static func identifier(project: String, id: String, kind: DesktopAlertSignal.Kind, installation: String) -> String {
        let values = [installation, project, kind.rawValue, id]
        let bytes = values.flatMap { Array("\($0.utf8.count):\($0)".utf8) }
        return "checklist." + SHA256.hash(data: Data(bytes)).map { String(format: "%02x", $0) }.joined()
    }

    func authorizedTarget(installation: String, eligible: [DesktopAlertSignal]) -> StorageLink? {
        guard self.installation == installation else { return nil }
        return eligible.contains(where: {
            $0.id.opaqueID == id.opaqueID && $0.kind == kind && $0.project.opaqueID == project.opaqueID && $0.target == target
        })
            ? target : nil
    }

    static func decode(_ data: Data?, identifier: String) -> Self? {
        guard let data, let route = try? JSONDecoder().decode(Self.self, from: data), route.identifier == identifier else { return nil }
        return route
    }
}
