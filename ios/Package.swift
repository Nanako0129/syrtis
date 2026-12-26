// swift-tools-version: 6.2
import PackageDescription

// The iPhone app's code, apart from the app and widget entry points in App/.
// macOS is a platform only so the screens can be rendered to PNG and tested
// without a simulator; nothing here ships on the Mac.
let themes = ["Contour", "Sky", "Tide", "Dial", "Hours", "Cards"]

let package = Package(
    name: "SyrtisMobile",
    defaultLocalization: "en",
    platforms: [.iOS(.v26), .watchOS(.v26), .macOS(.v15)],
    products: [
        .library(name: "MobileCore", targets: ["MobileCore"]),
        .library(name: "MobileScreens", targets: ["MobileScreens"]),
        .library(name: "MobileThemes", targets: ["MobileThemes"]),
        .library(name: "MobileWatch", targets: ["MobileWatch"]),
    ],
    dependencies: [.package(path: "../shared/SyrtisSnapshot")],
    targets: [
        .target(
            name: "MobileCore",
            dependencies: [.product(name: "SyrtisSnapshot", package: "SyrtisSnapshot")],
            resources: [.process("Resources")]),
        .target(name: "MobileRender", dependencies: ["MobileCore"]),
        .target(name: "MobileWatch", dependencies: ["MobileCore"]),
        .target(name: "MobileScreens", dependencies: ["MobileCore"]),
        .executableTarget(
            name: "render-screens", dependencies: ["MobileCore", "MobileScreens", "MobileRender"]),
        .target(
            name: "MobileThemes",
            dependencies: ["MobileCore"] + themes.map { .target(name: "Theme\($0)") }),
        .executableTarget(
            name: "render-boards", dependencies: ["MobileCore", "MobileRender", "MobileThemes", "MobileWatch"]),
        .testTarget(name: "MobileCoreTests", dependencies: ["MobileCore", "MobileWatch"]),
    ]
        // One library and one renderer per theme, so a theme that does not
        // compile never stops another theme from rendering.
        + themes.flatMap { name -> [Target] in
            [
                .target(name: "Theme\(name)", dependencies: ["MobileCore"]),
                .executableTarget(
                    name: "render-\(name.lowercased())",
                    dependencies: ["MobileCore", "MobileRender", .target(name: "Theme\(name)")]),
            ]
        }
)
