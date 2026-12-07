import Foundation

struct Frame {
    let type: String
    let cursor: String?
    let data: Data
}

struct FrameParser {
    private var line = Data()
    private var type = "message"
    private var id: String?
    private var data = Data()
    private var hasData = false
    private var hasComment = false
    private var skipLF = false
    private var first = true

    mutating func push(_ byte: UInt8) throws -> Frame? {
        if skipLF {
            skipLF = false
            if byte == 10 { return nil }
        }
        if byte != 10 && byte != 13 {
            line.append(byte)
            return nil
        }
        skipLF = byte == 13
        guard var text = String(data: line, encoding: .utf8) else { throw ClientError.invalidResponse }
        line.removeAll(keepingCapacity: true)
        if first {
            first = false
            if text.hasPrefix("\u{feff}") { text.removeFirst() }
        }
        if text.isEmpty { return finishFrame() }
        readField(text)
        return nil
    }

    private mutating func finishFrame() -> Frame? {
        let frame: Frame?
        if hasData { frame = Frame(type: type, cursor: id, data: data) }
        else if hasComment { frame = Frame(type: "heartbeat", cursor: nil, data: Data()) }
        else { frame = nil }
        type = "message"
        id = nil
        data = Data()
        hasData = false
        hasComment = false
        return frame
    }

    private mutating func readField(_ text: String) {
        let key = text.prefix { $0 != ":" }
        var value = text.dropFirst(key.count)
        if value.first == ":" { value = value.dropFirst() }
        if value.first == " " { value = value.dropFirst() }
        switch key {
        case "": hasComment = text.hasPrefix(":") || hasComment
        case "event": type = String(value)
        case "id": id = String(value)
        case "data":
            if hasData { data.append(10) }
            data.append(contentsOf: value.utf8)
            hasData = true
        default: break
        }
    }
}
