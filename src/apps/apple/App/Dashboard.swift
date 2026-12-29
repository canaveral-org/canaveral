import Canaveral
import SwiftUI

struct Dashboard: View {
    private struct AppSection: Identifiable {
        let organisationID: UUID
        let project: Project
        let apps: [ShownApp]
        var id: UUID { project.id }
    }

    let client: CanaveralClient
    let sessionEnded: @MainActor () -> Void
    @Environment(\.openURL) private var openURL
    @Environment(\.scenePhase) private var scenePhase
    @State private var sections: [AppSection] = []
    @State private var busy = false
    @State private var loaded = false
    @State private var failure: String?

    var body: some View {
        List {
            if let failure {
                Section { Label(failure, systemImage: "exclamationmark.circle") }
            }
            if !loaded && failure == nil {
                ProgressView("Loading apps…")
            }
            if loaded && sections.allSatisfy({ $0.apps.isEmpty }) {
                ContentUnavailableView("No apps shown", systemImage: "square.grid.2x2")
            }
            ForEach(sections.filter { !$0.apps.isEmpty }) { section in
                Section(section.project.name) {
                    ForEach(section.apps, id: \.id) { app in
                        NavigationLink {
                            detail(appID: app.id, projectID: section.id)
                        } label: {
                            VStack(alignment: .leading, spacing: 4) {
                                Text(app.name).font(.headline)
                                Text(state(app.state)).foregroundStyle(.secondary)
                            }
                            .accessibilityElement(children: .combine)
                            .accessibilityIdentifier("app-\(app.id.uuidString)")
                        }
                    }
                }
            }
        }
        .navigationTitle("Apps")
        .refreshable { await reload() }
        .task(id: scenePhase) {
            guard scenePhase == .active else { return }
            // Tile-specific changes do not currently publish a watch message.
            while !Task.isCancelled {
                await reload()
                do { try await Task.sleep(for: .seconds(15)) } catch { break }
            }
        }
        .task(id: ScopeID(active: scenePhase == .active, projects: sections.map(\.id))) {
            guard scenePhase == .active else { return }
            await withTaskGroup(of: Void.self) { tasks in
                for section in sections {
                    let scope = WatchScope.project(organisationID: section.organisationID, projectID: section.id)
                    tasks.addTask { await follow(scope) }
                }
            }
        }
    }

    private struct ScopeID: Equatable {
        let active: Bool
        let projects: [UUID]
    }

    @ViewBuilder private func detail(appID: UUID, projectID: UUID) -> some View {
        if let app = sections.first(where: { $0.id == projectID })?.apps.first(where: { $0.id == appID }) {
            List {
                LabeledContent("State", value: state(app.state))
                if !app.descriptionText.isEmpty { Text(app.descriptionText) }
                if let address = app.url, let url = URL(string: address),
                   url.scheme == "https", url.host() != nil {
                    Button("Open app", systemImage: "arrow.up.right.square") { openURL(url) }
                        .accessibilityHint("Opens the public address in your browser")
                }
            }
            .navigationTitle(app.name)
        } else {
            ContentUnavailableView("App unavailable", systemImage: "square.grid.2x2")
        }
    }

    private func state(_ value: AppState) -> String {
        switch value {
        case .works: "Working"
        case .starting: "Starting"
        case .updating: "Updating"
        case .broken: "Unavailable"
        case .unrecognized: "Unknown state"
        }
    }

    private func follow(_ scope: WatchScope) async {
        do {
            for try await event in client.watch(scope) {
                switch event {
                case .signedOut: sessionEnded(); return
                case .accessLost, .relist: await reload()
                case let .message(message):
                    switch message {
                    case .watchUpsert, .watchDelete: await reload()
                    default: break
                    }
                case .live, .reconnecting: break
                }
            }
        } catch {
            if !Task.isCancelled { await reload() }
        }
    }

    private func reload() async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            var current: [AppSection] = []
            for organisation in try await client.organisations().items {
                let projects: [Project]
                do {
                    projects = try await client.projects(organisationID: organisation.id).items
                } catch let error as CanaveralError where error.code == .forbidden || error.code == .notFound {
                    continue
                }
                for project in projects {
                    do {
                        let apps = try await client.listShownApps(organisationId: organisation.id, projectId: project.id)
                        current.append(AppSection(organisationID: organisation.id, project: project, apps: apps.value.items))
                    } catch let error as CanaveralError where error.code == .forbidden || error.code == .notFound {
                        continue
                    }
                }
            }
            guard !Task.isCancelled else { return }
            sections = current
            loaded = true
            failure = nil
        } catch let error as CanaveralError {
            if error.status == 401 { sessionEnded() }
            else if error.kind != .cancelled { failure = error.localizedDescription }
        } catch {
            failure = error.localizedDescription
        }
    }
}
