import SwiftUI

@main struct Hello: App {
    @State private var name = ""
    @State private var text = "Nobody yet"

    var body: some Scene {
        WindowGroup {
            VStack(spacing: 30) {
                TextField("Name", text: $name)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                Button("Greet") { text = "Hello \(name)" }
                Text(text)
            }
            .padding(40)
        }
    }
}
