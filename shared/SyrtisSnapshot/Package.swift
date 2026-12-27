// swift-tools-version: 6.0
import PackageDescription

// What the Mac app writes and the iPhone app reads. Both build this one copy,
// so neither can change the format alone. Foundation only.
let package = Package(
    name: "SyrtisSnapshot",
    platforms: [.macOS(.v14), .iOS("26.0"), .watchOS("26.0")],
    products: [.library(name: "SyrtisSnapshot", targets: ["SyrtisSnapshot"])],
    targets: [
        .target(name: "SyrtisSnapshot"),
        .testTarget(
            name: "SyrtisSnapshotTests", dependencies: ["SyrtisSnapshot"],
            resources: [.copy("Fixtures")]),
    ]
)
