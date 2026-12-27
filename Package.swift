// swift-tools-version: 6.0
import PackageDescription

// The Rust staticlib must be built first: `cargo build --release` (or `make`).
// `swift build` must run from the repo root so the relative -L path resolves.
let package = Package(
    name: "Syrtis",
    platforms: [.macOS(.v14)],
    products: [
        .executable(name: "crosscheck-harness", targets: ["CrossCheckHarness"]),
    ],
    dependencies: [
        .package(url: "https://github.com/sparkle-project/Sparkle", from: "2.6.0"),
        // The format the iPhone app reads, shared with ios/.
        .package(path: "shared/SyrtisSnapshot"),
    ],
    targets: [
        .target(name: "CTB", path: "Sources/CTB"),
        .target(
            name: "TokenBarCore",
            dependencies: ["CTB"],
            path: "Sources/TokenBarCore"
        ),
        .executableTarget(
            name: "Syrtis",
            dependencies: [
                "TokenBarCore",
                "PhoneSyncCore",
                .product(name: "Sparkle", package: "Sparkle"),
                .product(name: "SyrtisSnapshot", package: "SyrtisSnapshot"),
            ],
            path: "Sources/Syrtis",
            resources: [
                .copy("Resources/agent-icons"),
                .copy("Resources/brandmark.pdf"),
                .copy("Resources/anim-cat2"),
                .copy("Resources/anim-cat2-light"),
                .copy("Resources/anim-parrot"),
                .copy("Resources/anim-parrot-light"),
                .copy("Resources/anim-sand0"),
                .copy("Resources/anim-sand0-light"),
                .copy("Resources/anim-sand1"),
                .copy("Resources/anim-sand1-light"),
                .copy("Resources/anim-sand2"),
                .copy("Resources/anim-sand2-light"),
                .copy("Resources/anim-sand3"),
                .copy("Resources/anim-sand3-light"),
                .copy("Resources/third-party"),
                // Keep the .lproj directories at the package resource-bundle
                // root so direct `swift run` can stage them beside the
                // executable for Bundle.main/SwiftUI lookup.
                .copy("Resources/Localizations/en.lproj"),
                .copy("Resources/Localizations/zh-Hans.lproj"),
                .copy("Resources/Localizations/zh-Hant.lproj"),
            ],
            linkerSettings: rustLinkerSettings
        ),
        // What the app and its iCloud helper say to each other, and what the
        // helper decides. Without CloudKit, so the app can test it.
        .target(
            name: "PhoneSyncCore",
            dependencies: [.product(name: "SyrtisSnapshot", package: "SyrtisSnapshot")],
            path: "Sources/PhoneSyncCore"
        ),
        // The one program that talks to iCloud. The app starts it and never
        // links it: the entitlement it needs may not be on the app itself.
        .executableTarget(
            name: "SyrtisSync",
            dependencies: ["PhoneSyncCore", .product(name: "SyrtisSnapshot", package: "SyrtisSnapshot")],
            path: "Sources/SyrtisSync"
        ),
        // Swift↔C# fixture cross-check harness. Depends on TokenBarCore (which
        // links the Rust staticlib), so it needs the same rustLinkerSettings.
        // Format.swift is symlinked in from Sources/Syrtis so the harness
        // compiles the exact shipping formatter source, not a reimplementation.
        .executableTarget(
            name: "CrossCheckHarness",
            dependencies: ["TokenBarCore"],
            path: "Sources/CrossCheckHarness",
            linkerSettings: rustLinkerSettings
        ),
    ]
)

// The Rust staticlib must already exist (cargo build --release) and the link
// must run from the repo root for the relative -L path to resolve.
var rustLinkerSettings: [LinkerSetting] {
    [
        // The archive is named as an explicit linker input, NOT -l: since the
        // crate also builds a cdylib for the Windows port's P/Invoke, both
        // libtb_core_ffi.a and .dylib sit in target/release, and Darwin's
        // -l lookup prefers the dylib — which would silently turn the app's
        // Rust linkage dynamic with a build-tree absolute path (Codex review
        // finding, verified with otool -L).
        .unsafeFlags(["-Xlinker", "target/release/libtb_core_ffi.a"]),
        // Sparkle.framework rides in Contents/Frameworks inside the .app.
        .unsafeFlags(["-Xlinker", "-rpath", "-Xlinker", "@executable_path/../Frameworks"]),
        .linkedFramework("Security"),
        .linkedFramework("SystemConfiguration"),
        .linkedFramework("CoreFoundation"),
        .linkedLibrary("c++"),
        .linkedLibrary("resolv"),
    ]
}
