import AppKit
import Carbon.HIToolbox
import os

package struct QuickCaptureShortcut: Codable, Equatable, Sendable {
    private static let key = "quickCaptureShortcut"
    private static let enabledKey = "quickCaptureShortcutEnabled"
    package static let standard = Self(
        keyCode: UInt32(kVK_ANSI_N), modifiers: UInt32(controlKey | optionKey | cmdKey), label: "N"
    )

    let keyCode: UInt32
    let modifiers: UInt32
    let label: String

    package var display: String {
        let symbols = [(controlKey, "⌃"), (optionKey, "⌥"), (shiftKey, "⇧"), (cmdKey, "⌘")]
        return symbols.filter { modifiers & UInt32($0.0) != 0 }.map(\.1).joined() + label
    }

    package static func record(keyCode: UInt16, flags: NSEvent.ModifierFlags, characters: String?) -> Self? {
        let modifiers = carbonModifiers(flags)
        let reserved = [kVK_Escape, kVK_Return, kVK_ANSI_KeypadEnter, kVK_Tab, kVK_Delete, kVK_ForwardDelete]
        guard modifiers & UInt32(cmdKey | controlKey | optionKey) != 0, !reserved.contains(Int(keyCode)),
              let characters, !characters.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
        return .init(keyCode: UInt32(keyCode), modifiers: modifiers, label: characters.uppercased())
    }

    private static func carbonModifiers(_ flags: NSEvent.ModifierFlags) -> UInt32 {
        let flagsAndBits = [(NSEvent.ModifierFlags.command, cmdKey), (.option, optionKey),
                            (.control, controlKey), (.shift, shiftKey)]
        return flagsAndBits.reduce(into: 0) { bits, pair in
            if flags.contains(pair.0) { bits |= UInt32(pair.1) }
        }
    }

    package static func load(_ defaults: UserDefaults = .standard) -> Self? {
        guard defaults.object(forKey: enabledKey) as? Bool ?? true else { return nil }
        return defaults.data(forKey: key).flatMap { try? JSONDecoder().decode(Self.self, from: $0) } ?? standard
    }

    package static func save(_ shortcut: Self?, in defaults: UserDefaults = .standard) {
        defaults.set(shortcut != nil, forKey: enabledKey)
        if let shortcut { defaults.set(try? JSONEncoder().encode(shortcut), forKey: key) }
    }
}

package protocol CaptureShortcutRegistration: AnyObject, Sendable {
    func unregister()
}

private final class CarbonShortcutRegistration: CaptureShortcutRegistration, @unchecked Sendable {
    private struct Resources: @unchecked Sendable {
        var key: EventHotKeyRef?
        var handler: EventHandlerRef?
        var context: Unmanaged<CarbonShortcutRegistration>?

        var isEmpty: Bool { key == nil && handler == nil && context == nil }
    }

    private struct State: @unchecked Sendable {
        var resources = Resources()
        var action: (@MainActor () -> Void)?
    }

    private let state = OSAllocatedUnfairLock(initialState: State())

    init?(_ shortcut: QuickCaptureShortcut, action: @escaping @MainActor () -> Void) {
        state.withLock { $0.action = action }
        var spec = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
        let retained = Unmanaged.passRetained(self)
        var installedHandler: EventHandlerRef?
        let installed = InstallEventHandler(GetApplicationEventTarget(), { _, event, context in
            guard let event, let context, capturesShortcut(event) else { return OSStatus(eventNotHandledErr) }
            let box = Unmanaged<CarbonShortcutRegistration>.fromOpaque(context).takeUnretainedValue()
            box.invoke()
            return noErr
        }, 1, &spec, retained.toOpaque(), &installedHandler)
        var installedKey: EventHotKeyRef?
        let id = EventHotKeyID(signature: captureShortcutSignature, id: 1)
        guard installed == noErr,
              RegisterEventHotKey(shortcut.keyCode, shortcut.modifiers, id, GetApplicationEventTarget(), 0, &installedKey) == noErr
        else {
            if let installedHandler { RemoveEventHandler(installedHandler) }
            state.withLock { $0.action = nil }
            retained.release()
            return nil
        }
        let resources = Resources(key: installedKey, handler: installedHandler, context: retained)
        state.withLock { $0.resources = resources }
    }

    private func invoke() {
        guard let callback = state.withLock({ $0.action }) else { return }
        MainActor.assumeIsolated { callback() }
    }

    func unregister() {
        let taken = state.withLock { state -> Resources in
            let current = state.resources
            state.resources = Resources()
            state.action = nil
            return current
        }
        guard !taken.isEmpty else { return }
        let releaseResources: @Sendable () -> Void = {
            if let key = taken.key { UnregisterEventHotKey(key) }
            if let handler = taken.handler { RemoveEventHandler(handler) }
            taken.context?.release()
        }
        if Thread.isMainThread {
            releaseResources()
        } else {
            DispatchQueue.main.async(execute: releaseResources)
        }
    }
}

@MainActor
package final class RegisteredCaptureShortcut {
    private let registration: any CaptureShortcutRegistration

    package init?(_ shortcut: QuickCaptureShortcut, action: @escaping @MainActor () -> Void) {
        guard let registration = CarbonShortcutRegistration(shortcut, action: action) else { return nil }
        self.registration = registration
    }

    package init(registration: any CaptureShortcutRegistration) {
        self.registration = registration
    }

    deinit {
        registration.unregister()
    }

    package func unregister() {
        registration.unregister()
    }
}

private let captureShortcutSignature = OSType(0x434B_4C54)

private func capturesShortcut(_ event: EventRef) -> Bool {
    var id = EventHotKeyID()
    let result = GetEventParameter(event, EventParamName(kEventParamDirectObject), EventParamType(typeEventHotKeyID),
                                   nil, MemoryLayout<EventHotKeyID>.size, nil, &id)
    return result == noErr && id.signature == captureShortcutSignature && id.id == 1
}
