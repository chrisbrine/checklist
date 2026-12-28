import Foundation

public enum IntegrationCheckInterval {
    static let hoursRange = 0.1...720.0
    public static var rangeHint: String { "\(text(hoursRange.lowerBound))–\(text(hoursRange.upperBound))" }
    static var rangeError: String { "Enter \(rangeHint) hours. The minimum is 6 minutes." }

    static func parse(_ input: String, locale: Locale = .current) -> Double? {
        let number = input.trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: locale.decimalSeparator ?? ".", with: ".")
        guard number.allSatisfy({ $0.isNumber || $0 == "." }) else { return nil }
        return Double(number)
    }

    public static func text(_ hours: Double, locale: Locale = .current) -> String {
        let value = String(hours)
        if value.hasSuffix(".0") { return String(value.dropLast(2)) }
        return value.replacingOccurrences(of: ".", with: locale.decimalSeparator ?? ".")
    }

    public static func label(_ hours: Double) -> String {
        if hours == 1 { return "1 hour" }
        if hours < 1, let minutes = Int(exactly: hours * 60) { return "\(minutes) minutes" }
        return "\(text(hours)) hours"
    }
}
