import Canaveral
import Foundation
import Security

struct SavedSession: Codable, CanaveralValueType {
    let address: String
    let token: SessionToken
}

@MainActor
protocol CredentialStore {
    func load() throws -> SavedSession?
    func save(_ session: SavedSession) throws
    func clear() throws
}

struct KeychainCredentials: CredentialStore {
    private let query: [String: Any] = [
        kSecClass as String: kSecClassGenericPassword,
        kSecAttrService as String: "org.canaveral.mobile",
        kSecAttrAccount as String: "current-session",
    ]

    func load() throws -> SavedSession? {
        var request = query
        request[kSecReturnData as String] = true
        request[kSecMatchLimit as String] = kSecMatchLimitOne
        var item: CFTypeRef?
        let status = SecItemCopyMatching(request as CFDictionary, &item)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let bytes = item as? Data else { throw KeychainFailure() }
        return try JSONDecoder().decode(SavedSession.self, from: bytes)
    }

    func save(_ session: SavedSession) throws {
        let bytes = try JSONEncoder().encode(session)
        let data = [kSecValueData as String: bytes]
        let updated = SecItemUpdate(query as CFDictionary, data as CFDictionary)
        if updated == errSecItemNotFound {
            var item = query
            item[kSecValueData as String] = bytes
            item[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
            guard SecItemAdd(item as CFDictionary, nil) == errSecSuccess else { throw KeychainFailure() }
        } else if updated != errSecSuccess {
            throw KeychainFailure()
        }
    }

    func clear() throws {
        let status = SecItemDelete(query as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else { throw KeychainFailure() }
    }
}

final class MemoryCredentials: CredentialStore {
    private var session: SavedSession?
    func load() -> SavedSession? { session }
    func save(_ session: SavedSession) { self.session = session }
    func clear() { session = nil }
}

private struct KeychainFailure: LocalizedError {
    var errorDescription: String? { "Could not access the saved sign-in." }
}
