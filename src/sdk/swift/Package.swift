// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "Canaveral",
    platforms: [.macOS(.v15), .iOS(.v18)],
    products: [.library(name: "Canaveral", targets: ["Canaveral"])],
    targets: [
        .binaryTarget(name: "CanaveralBridge", path: "dist/CanaveralBridge.xcframework"),
        .target(
            name: "Canaveral",
            dependencies: ["CanaveralBridge"],
            linkerSettings: [
                .linkedFramework("Security"),
                .linkedFramework("SystemConfiguration"),
                .linkedFramework("CoreFoundation"),
                .linkedLibrary("iconv")
            ]
        ),
        .testTarget(name: "CanaveralTests", dependencies: ["Canaveral"])
    ]
)
