import Canaveral
import Foundation
import XCTest

final class CanaveralTests: XCTestCase {
    private struct Fixture {
        let address: String
        let account: UUID
        let organisation: UUID
        let project: UUID
        let service: UUID

        init() throws {
            let env = ProcessInfo.processInfo.environment
            guard let address = env["CANAVERAL_TEST_ADDRESS"] else {
                throw XCTSkip("Start the throwaway daemon with test-with-daemon.sh")
            }
            self.address = address
            self.account = try XCTUnwrap(env["CANAVERAL_TEST_ACCOUNT"].flatMap(UUID.init(uuidString:)))
            self.organisation = try XCTUnwrap(env["CANAVERAL_TEST_ORGANISATION"].flatMap(UUID.init(uuidString:)))
            self.project = try XCTUnwrap(env["CANAVERAL_TEST_PROJECT"].flatMap(UUID.init(uuidString:)))
            self.service = try XCTUnwrap(env["CANAVERAL_TEST_SERVICE"].flatMap(UUID.init(uuidString:)))
        }

        func signIn() async throws -> CanaveralClient {
            let client = try await CanaveralClient(address: address)
            let session = try await client.signIn(accountID: account, password: .init("Local Console integration fixture password"))
            XCTAssertEqual(session.session.accountId, account)
            XCTAssertGreaterThan(session.session.expiresAt, session.session.createdAt)
            XCTAssertFalse(String(describing: session).contains(session.token.reveal()))
            XCTAssertFalse(String(reflecting: session.token).contains(session.token.reveal()))
            return try await client.authenticated(with: session.token)
        }

        var scope: WatchScope { .project(organisationID: organisation, projectID: project) }
    }

    @MainActor
    func testSessionReadChangeAndRefusal() async throws {
        let fixture = try Fixture()
        let anonymous = try await CanaveralClient(address: fixture.address)
        do {
            _ = try await anonymous.getMe()
            XCTFail("Expected the API to refuse an anonymous read")
        } catch {
            XCTAssertEqual(error.kind, .api)
            XCTAssertEqual(error.code, .unauthenticated)
            XCTAssertEqual(error.status, 401)
        }
        let client = try await fixture.signIn()
        let me = try await client.getMe()
        XCTAssertEqual(me.value.account.id, fixture.account)
        let organisations = try await client.organisations()
        XCTAssertTrue(organisations.items.contains { $0.id == fixture.organisation })
        let projects = try await client.projects(organisationID: fixture.organisation)
        XCTAssertTrue(projects.items.contains { $0.id == fixture.project })

        let before = try await client.listShownApps(organisationId: fixture.organisation, projectId: fixture.project)
        let app = try XCTUnwrap(before.value.items.first { $0.id == fixture.service })
        XCTAssertEqual(app.name, "Fixture board")
        _ = try await client.setAppFavourite(
            organisationId: fixture.organisation, projectId: fixture.project, resourceId: fixture.service,
            body: AppFavourite(favourite: !app.favourite)
        )
        let after = try await client.listShownApps(organisationId: fixture.organisation, projectId: fixture.project)
        XCTAssertEqual(after.value.items.first { $0.id == fixture.service }?.favourite, !app.favourite)
        _ = try await client.signOut()
        do {
            _ = try await client.getMe()
            XCTFail("Expected the API to revoke the session")
        } catch {
            XCTAssertEqual(error.code, .unauthenticated)
        }
    }

    @MainActor
    func testWatchDeliversProjectChange() async throws {
        let fixture = try Fixture()
        let client = try await fixture.signIn()
        let project = try await client.getProject(organisationId: fixture.organisation, projectId: fixture.project)
        let version = try XCTUnwrap(project.version)
        try await withThrowingTaskGroup(of: Void.self) { tasks in
            tasks.addTask {
                var events = client.watch(fixture.scope).makeAsyncIterator()
                while let event = try await events.next() {
                    guard case .live = event else { continue }
                    _ = try await client.editProject(
                        organisationId: fixture.organisation, projectId: fixture.project,
                        version: version, body: NamePatch(name: "Fixture project updated")
                    )
                    while let update = try await events.next() {
                        if case let .message(.watchUpsert(change)) = update,
                           change.subject.id == fixture.project, change.resourceVersion > version { return }
                    }
                    break
                }
                XCTFail("Watch ended before the changed project arrived")
            }
            tasks.addTask {
                try await Task.sleep(for: .seconds(10))
                XCTFail("Watch timed out")
            }
            defer { tasks.cancelAll() }
            _ = try await tasks.next()
        }
        _ = try await client.signOut()
    }

    @MainActor
    func testCancellingClosesWatch() async throws {
        let fixture = try Fixture()
        let client = try await fixture.signIn()
        let (ready, signal) = AsyncStream<Void>.makeStream()
        let listening = Task { () -> CanaveralError.Kind? in
            do {
                for try await event in client.watch(fixture.scope) {
                    if case .message(.watchCheckpoint) = event { signal.yield(()) }
                }
                return nil
            } catch let error as CanaveralError {
                return error.kind
            } catch {
                XCTFail("Unexpected watch error")
                return nil
            }
        }
        defer {
            listening.cancel()
            signal.finish()
        }
        await withTaskGroup(of: Void.self) { tasks in
            tasks.addTask {
                for await _ in ready { return }
            }
            tasks.addTask {
                do { try await Task.sleep(for: .seconds(10)) } catch { return }
                XCTFail("Watch did not send its initial checkpoint")
            }
            _ = await tasks.next()
            tasks.cancelAll()
        }
        // The next poll should be waiting on the socket when cancellation arrives.
        try await Task.sleep(for: .milliseconds(150))
        let start = ContinuousClock.now
        listening.cancel()
        let kind = await listening.value
        XCTAssertEqual(kind, .cancelled)
        XCTAssertLessThan(start.duration(to: .now), .seconds(1))
        _ = try await client.signOut()
    }

    func testUnknownEnumAndUnionRoundTrip() throws {
        let unknown = Data("\"starting_slowly\"".utf8)
        let state = try JSONDecoder().decode(AppState.self, from: unknown)
        XCTAssertEqual(state, .unrecognized("starting_slowly"))
        XCTAssertEqual(try JSONEncoder().encode(state), unknown)

        let body = Data(#"{"kind":"future","settings":{"private":"opaque"}}"#.utf8)
        let target = try JSONDecoder().decode(AppTarget.self, from: body)
        guard case let .unknown(payload) = target else {
            return XCTFail("Expected a preserved future variant")
        }
        XCTAssertEqual(payload, .object(["kind": .string("future"), "settings": .object(["private": .string("opaque")])]))
        XCTAssertFalse(String(reflecting: target).contains("opaque"))
        XCTAssertEqual(try JSONDecoder().decode(CanaveralValue.self, from: JSONEncoder().encode(target)), payload)
    }

    @MainActor
    func testConnectionLinkPinsTLSForHTTPAndWatch() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let link = env["CANAVERAL_TEST_TLS_LINK"], !link.isEmpty else {
            throw XCTSkip("Set CANAVERAL_FIXTURE_TLS_IP to an address of the fixture host")
        }
        let origin = try XCTUnwrap(env["CANAVERAL_TEST_TLS_ORIGIN"])
        let anonymous = try await CanaveralClient(address: origin)
        do {
            _ = try await anonymous.getMe()
            XCTFail("The private certificate must be refused without the connection link")
        } catch {
            XCTAssertEqual(error.kind, .certificate)
        }
        let fixture = try Fixture()
        let pinned = try await CanaveralClient(address: link)
        let session = try await pinned.signIn(
            accountID: fixture.account, password: .init("Local Console integration fixture password")
        )
        let client = try await pinned.authenticated(with: session.token)
        let me = try await client.getMe()
        XCTAssertEqual(me.value.account.id, fixture.account)
        var watch = client.watch(fixture.scope).makeAsyncIterator()
        guard case .relist = try await watch.next() else {
            return XCTFail("The pinned WebSocket did not receive a checkpoint")
        }
        guard case .live = try await watch.next() else {
            return XCTFail("The pinned WebSocket did not become live")
        }
        _ = try await client.signOut()
    }

    @MainActor
    func testPublicTLSReachesHTTP() async throws {
        guard let address = ProcessInfo.processInfo.environment["CANAVERAL_TEST_PUBLIC_TLS"],
              !address.isEmpty else { throw XCTSkip("Set CANAVERAL_TEST_PUBLIC_TLS to a public HTTPS origin") }
        let client = try await CanaveralClient(address: address)
        do {
            let reply = try await client.getMe()
            XCTAssertTrue((200..<300).contains(reply.status))
        } catch {
            XCTAssertNotNil(error.status, "Expected an HTTP response after TLS verification")
        }
    }
}
