import Foundation
import Security

/// The grant holds the device key password and, on the phone that created the
/// repository, the recovery password. It lives in the Keychain, readable only while
/// the phone is unlocked and never copied to another device or to iCloud. The
/// library receives the JSON as text, so no plaintext file is written.
///
/// The item sits in a Keychain group the app shares with its Files extension, so
/// the extension reads the same grant without a copy. An item an older build wrote
/// in the app's own group moves to the shared group on the first read.
enum GrantVault {
    private static let service = "io.github.lucaswilliameufrasio.satchel"
    static let main = "grant"
    /// The new grant while the recovery password changes. See `PhoneModel.changeRecovery`.
    static let pending = "grant-pending"

    /// `$(AppIdentifierPrefix)io.github.lucaswilliameufrasio.satchel.shared`, from Info.plist.
    static var sharedGroup: String? {
        guard let group = Bundle.main.object(forInfoDictionaryKey: "SatchelKeychainGroup") as? String,
              !group.isEmpty, !group.hasPrefix("$(")
        else {
            return nil
        }
        return group
    }

    private static func match(_ account: String) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
    }

    static func read(_ account: String = main) -> String? {
        var query = match(account)
        if let group = sharedGroup {
            query[kSecAttrAccessGroup as String] = group
        }
        query[kSecReturnData as String] = true
        query[kSecReturnAttributes as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var found: CFTypeRef?
        var status = SecItemCopyMatching(query as CFDictionary, &found)
        if status == errSecItemNotFound, sharedGroup != nil {
            query.removeValue(forKey: kSecAttrAccessGroup as String)
            status = SecItemCopyMatching(query as CFDictionary, &found)
        }
        guard status == errSecSuccess,
              let attributes = found as? [String: Any],
              let data = attributes[kSecValueData as String] as? Data,
              let text = String(data: data, encoding: .utf8)
        else {
            return nil
        }
        if let group = sharedGroup, let oldGroup = attributes[kSecAttrAccessGroup as String] as? String,
           group != oldGroup, write(text, account) {
            var legacy = match(account)
            legacy[kSecAttrAccessGroup as String] = oldGroup
            SecItemDelete(legacy as CFDictionary)
        }
        return text
    }

    @discardableResult
    static func write(_ text: String, _ account: String = main) -> Bool {
        var query = match(account)
        if let group = sharedGroup {
            query[kSecAttrAccessGroup as String] = group
        }
        let changes: [String: Any] = [
            kSecValueData as String: Data(text.utf8),
            kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
        ]
        let item = query.merging(changes) { _, value in value }
        let status = SecItemAdd(item as CFDictionary, nil)
        if status == errSecDuplicateItem {
            return SecItemUpdate(query as CFDictionary, changes as CFDictionary) == errSecSuccess
        }
        return status == errSecSuccess
    }

    static func clear(_ account: String = main) {
        SecItemDelete(match(account) as CFDictionary)
    }
}
