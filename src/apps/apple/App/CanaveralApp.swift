import Canaveral
import SwiftUI

@main
struct CanaveralApp: App {
    var body: some Scene {
        WindowGroup {
            Home(credentials: credentialStore)
                .preferredColorScheme(trialColorScheme)
        }
    }

    @MainActor private var credentialStore: any CredentialStore {
        #if DEBUG
        if ProcessInfo.processInfo.arguments.contains("--ui-test") { return MemoryCredentials() }
        #endif
        return KeychainCredentials()
    }

    private var trialColorScheme: ColorScheme? {
        #if DEBUG
        let args = ProcessInfo.processInfo.arguments
        if args.contains("--dark") { return .dark }
        if args.contains("--light") { return .light }
        #endif
        return nil
    }
}

private struct Home: View {
    private let credentials: any CredentialStore
    @State private var address = ""
    @State private var account = ""
    @State private var password = ""
    @State private var client: CanaveralClient?
    @State private var work: Task<Void, Never>?
    @State private var failure: String?
    @State private var restored = false

    init(credentials: any CredentialStore) {
        self.credentials = credentials
        #if DEBUG
        if ProcessInfo.processInfo.arguments.contains("--ui-test") {
            let fixture = ProcessInfo.processInfo.environment["CANAVERAL_TEST_ADDRESS"] ?? ""
            _address = State(initialValue: fixture)
            _account = State(initialValue: ProcessInfo.processInfo.environment["CANAVERAL_TEST_ACCOUNT"] ?? "")
            if fixture.hasPrefix("http://127.0.0.1:") {
                _password = State(initialValue: "Local Console integration fixture password")
            }
        }
        #endif
    }

    var body: some View {
        NavigationStack {
            Group {
                if let client {
                    Dashboard(client: client, sessionEnded: clearSession)
                        .toolbar {
                            Button("Sign out", action: signOut)
                                .disabled(work != nil)
                        }
                } else {
                    Form {
                        Section("Installation") {
                            TextField("Address or connection link", text: $address)
                                .textContentType(.URL)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                                .accessibilityIdentifier("installation-address")
                        }
                        Section("Account") {
                            TextField("Account ID", text: $account)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                                .accessibilityIdentifier("account-id")
                            SecureField("Password", text: $password)
                                .textContentType(.password)
                                .accessibilityIdentifier("password")
                                .onSubmit(signIn)
                            Button("Sign in", action: signIn)
                                .disabled(work != nil || address.isEmpty || account.isEmpty || password.isEmpty)
                        }
                        if work != nil { ProgressView("Signing in…") }
                    }
                    .navigationTitle("Canaveral")
                }
            }
        }
        .task {
            guard !restored else { return }
            restored = true
            do {
                if let saved = try credentials.load() {
                    let available = try await CanaveralClient(address: saved.address).authenticated(with: saved.token)
                    _ = try await available.getMe()
                    client = available
                }
            } catch let error as CanaveralError where error.status == 401 {
                clearSession()
            } catch {
                failure = error.localizedDescription
            }
        }
        .alert("Canaveral", isPresented: Binding(
            get: { failure != nil }, set: { if !$0 { failure = nil } }
        )) {
            Button("OK", role: .cancel) { failure = nil }
        } message: { Text(failure ?? "") }
    }

    private func signIn() {
        guard work == nil, !password.isEmpty else { return }
        guard let id = UUID(uuidString: account.trimmingCharacters(in: .whitespacesAndNewlines)) else {
            failure = "Enter your account ID as a UUID."
            return
        }
        let address = address.trimmingCharacters(in: .whitespacesAndNewlines)
        let secret = CanaveralSecret(password)
        password = ""
        work = Task {
            defer { work = nil }
            do {
                let anonymous = try await CanaveralClient(address: address)
                let session = try await anonymous.signIn(accountID: id, password: secret)
                let authenticated = try await anonymous.authenticated(with: session.token)
                try credentials.save(SavedSession(address: address, token: session.token))
                self.client = authenticated
            } catch {
                failure = error.localizedDescription
            }
        }
    }

    private func signOut() {
        guard let client, work == nil else { return }
        work = Task {
            defer { work = nil }
            do {
                _ = try await client.signOut()
            } catch let error as CanaveralError {
                if error.status != 401 { failure = error.localizedDescription }
            } catch {
                failure = error.localizedDescription
            }
            clearSession()
        }
    }

    private func clearSession() {
        client = nil
        password = ""
        do {
            try credentials.clear()
        } catch {
            failure = error.localizedDescription
        }
    }
}
