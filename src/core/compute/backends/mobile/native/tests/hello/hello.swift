import CoreLocation
import SwiftUI
import UserNotifications
import os

/// Shows what the device tells an app, so that a test can read it from the screen.
@Observable final class Device: NSObject, CLLocationManagerDelegate, UNUserNotificationCenterDelegate {
    var place = "nowhere"
    var message = "no message"
    private let locations = CLLocationManager()

    override init() {
        super.init()
        UNUserNotificationCenter.current().delegate = self
        locations.delegate = self
    }

    func locationManagerDidChangeAuthorization(_ manager: CLLocationManager) {
        if manager.authorizationStatus == .notDetermined || manager.authorizationStatus == .denied {
            place = "nowhere"
        } else {
            manager.startUpdatingLocation()
        }
    }

    func locationManager(_: CLLocationManager, didUpdateLocations found: [CLLocation]) {
        guard let last = found.last?.coordinate else { return }
        place = String(format: "%.2f %.2f", last.latitude, last.longitude)
    }

    func locationManager(_: CLLocationManager, didFailWithError _: Error) {}

    func userNotificationCenter(
        _: UNUserNotificationCenter, willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        message = notification.request.content.body
        return []
    }
}

@main struct Hello: App {
    @State private var name = ""
    @State private var text = "Nobody yet"
    @State private var device = Device()

    var body: some Scene {
        WindowGroup {
            VStack(spacing: 12) {
                TextField("Name", text: $name)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                Button("Greet") {
                    let greeted = name.isEmpty ? "you" : name
                    text = "Hello \(greeted)"
                    Logger().notice("Greeted \(greeted, privacy: .public)")
                }
                Text(text)
                Text("Language \(Locale.preferredLanguages.first ?? "none")")
                Text("Region \(Locale.current.region?.identifier ?? "none")")
                Look()
                Text("Place \(device.place)")
                Text("Message \(device.message)")
                Button("Crash") { fatalError("As asked") }
            }
            .padding(20)
            .onOpenURL { text = "Opened \($0.host() ?? "nothing")" }
        }
    }
}

struct Look: View {
    @Environment(\.colorScheme) private var scheme

    var body: some View { Text(scheme == .dark ? "Dark" : "Light") }
}
