import Foundation

/// The contract's value types omit their fields in diagnostic output.
public protocol CanaveralValueType: Sendable, CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {}

extension CanaveralValueType {
    public var description: String { String(describing: Self.self) }
    public var debugDescription: String { description }
    public var customMirror: Mirror { Mirror(self, children: [:]) }
}

public struct CanaveralSecret: Codable, Equatable, CanaveralValueType {
    private let value: String

    public init(_ value: String) { self.value = value }

    /// Access the credential to hand it to a credential store or another API.
    public func reveal() -> String { value }

    public init(from decoder: any Decoder) throws {
        self.value = try decoder.singleValueContainer().decode(String.self)
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.singleValueContainer()
        try container.encode(value)
    }

    public var description: String { "[redacted]" }
}

public struct CanaveralNull: Codable, CanaveralValueType {
    public init() {}

    public init(from decoder: any Decoder) throws {
        let container = try decoder.singleValueContainer()
        guard container.decodeNil() else {
            throw DecodingError.typeMismatch(Self.self, .init(codingPath: decoder.codingPath, debugDescription: "Expected null"))
        }
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.singleValueContainer()
        try container.encodeNil()
    }
}

/// A value in a part of the API contract that permits arbitrary data.
public indirect enum CanaveralValue: Codable, Equatable, CanaveralValueType {
    case null
    case bool(Bool)
    case integer(Int64)
    case unsignedInteger(UInt64)
    case number(Double)
    case string(String)
    case array([Self])
    case object([String: Self])

    public init(from decoder: any Decoder) throws {
        let container = try decoder.singleValueContainer()
        if container.decodeNil() { self = .null }
        else if let value = try? container.decode(Bool.self) { self = .bool(value) }
        else if let value = try? container.decode(Int64.self) { self = .integer(value) }
        else if let value = try? container.decode(UInt64.self) { self = .unsignedInteger(value) }
        else if let value = try? container.decode(Double.self) { self = .number(value) }
        else if let value = try? container.decode(String.self) { self = .string(value) }
        else if let value = try? container.decode([Self].self) { self = .array(value) }
        else { self = .object(try container.decode([String: Self].self)) }
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.singleValueContainer()
        switch self {
        case .null: try container.encodeNil()
        case let .bool(value): try container.encode(value)
        case let .integer(value): try container.encode(value)
        case let .unsignedInteger(value): try container.encode(value)
        case let .number(value): try container.encode(value)
        case let .string(value): try container.encode(value)
        case let .array(value): try container.encode(value)
        case let .object(value): try container.encode(value)
        }
    }

    func matches(_ value: some Encodable) -> Bool {
        guard let data = try? WireCodec.encoder().encode(value),
              let encoded = try? WireCodec.decoder().decode(Self.self, from: data) else { return false }
        return self == encoded
    }
}

enum WireCodec {
    static func encoder() -> JSONEncoder {
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .secondsSince1970
        return encoder
    }

    static func decoder() -> JSONDecoder {
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .secondsSince1970
        return decoder
    }
}

struct WireKey: CodingKey {
    let stringValue: String
    var intValue: Int? { nil }
    init(_ key: String) { self.stringValue = key }
    init?(intValue: Int) { nil }
    init?(stringValue: String) { self.init(stringValue) }
}

extension KeyedDecodingContainer<WireKey> {
    func invalidConstant(_ key: WireKey) -> DecodingError {
        .dataCorruptedError(forKey: key, in: self, debugDescription: "Unexpected discriminator")
    }

    func extras(excluding known: Set<String>) throws -> [String: CanaveralValue] {
        var values: [String: CanaveralValue] = [:]
        for key in allKeys where !known.contains(key.stringValue) {
            values[key.stringValue] = try decode(CanaveralValue.self, forKey: key)
        }
        return values
    }
}

extension KeyedEncodingContainer<WireKey> {
    mutating func encodeExtras(_ values: [String: CanaveralValue], excluding known: Set<String>) throws {
        for (key, value) in values where !known.contains(key) {
            try encode(value, forKey: WireKey(key))
        }
    }
}
