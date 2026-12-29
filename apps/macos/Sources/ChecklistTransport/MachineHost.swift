import Foundation

package struct MachineHost: Equatable, Sendable {
    package let computer: String
    package let name: String
    package let platform: String

    package init(computer: String, name: String, platform: String) throws {
        guard Self.validComputer(computer), Self.validName(name), ["linux", "macos"].contains(platform) else {
            throw ClientError.invalidRequest
        }
        self.computer = computer
        self.name = name
        self.platform = platform
    }

    package init(wire: WatchValue) throws {
        guard Set(wire.fields.keys) == ["computer_id", "name", "platform"] else { throw ClientError.invalidRequest }
        try self.init(computer: wire.requiredText("computer_id"), name: wire.requiredText("name"),
                      platform: wire.requiredText("platform"))
    }

    package var fields: [String: WatchValue] {
        ["computer_id": .string(computer), "name": .string(name), "platform": .string(platform)]
    }

    static func validComputer(_ id: String) -> Bool {
        id.isWireUUID && id != "00000000-0000-0000-0000-000000000000"
    }

    static func validName(_ name: String) -> Bool {
        !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && name.unicodeScalars.count <= 128 &&
            !name.unicodeScalars.contains { $0.properties.generalCategory == .control }
    }
}
