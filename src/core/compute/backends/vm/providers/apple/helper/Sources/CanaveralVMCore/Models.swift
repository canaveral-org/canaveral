import Foundation

public enum JSONValue: Codable, Sendable, Equatable {
    case string(String), number(Double), bool(Bool), object([String: JSONValue]), array([JSONValue]), null
    public init(from decoder: any Decoder) throws {
        let c = try decoder.singleValueContainer()
        if c.decodeNil() { self = .null }
        else if let v = try? c.decode(Bool.self) { self = .bool(v) }
        else if let v = try? c.decode(Double.self) { self = .number(v) }
        else if let v = try? c.decode(String.self) { self = .string(v) }
        else if let v = try? c.decode([String: JSONValue].self) { self = .object(v) }
        else { self = .array(try c.decode([JSONValue].self)) }
    }

    public func encode(to encoder: any Encoder) throws {
        var c = encoder.singleValueContainer()
        switch self {
        case let .string(v): try c.encode(v)
        case let .number(v): try c.encode(v)
        case let .bool(v): try c.encode(v)
        case let .object(v): try c.encode(v)
        case let .array(v): try c.encode(v)
        case .null: try c.encodeNil()
        }
    }

    public var string: String? { if case let .string(v) = self { v } else { nil } }
    public var object: [String: JSONValue]? { if case let .object(v) = self { v } else { nil } }
    public var bool: Bool? { if case let .bool(v) = self { v } else { nil } }
}

public struct APIError: Codable,
    Sendable { public var message: String; public init(_ message: String) { self.message = message } }
public enum CanaveralError: Error, LocalizedError, Sendable {
    case invalid(String), unauthorized, unavailable(String), limit(String), interrupted
    public var errorDescription: String? {
        switch self {
        case let .invalid(s), let .unavailable(s), let .limit(s): s
        case .unauthorized: "Reconnect your account or device."
        case .interrupted: "The response was interrupted before completion."
        }
    }
}
