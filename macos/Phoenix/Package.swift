// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "PhoenixMacCore",
    platforms: [.macOS(.v15)],
    products: [.library(name: "PhoenixMacCore", targets: ["PhoenixMacCore"])],
    targets: [
        .target(
            name: "PhoenixMacCore",
            path: "Phoenix",
            exclude: [
                "Assets.xcassets",
                "Info.plist",
                "Phoenix.entitlements",
                "PhoenixApp.swift",
            ],
            sources: [
                "AppDelegate.swift",
                "Configuration.swift",
                "ErrorView.swift",
                "GlobalHotkey.swift",
                "LoadingView.swift",
                "LoginShellAndHelper.swift",
                "ManagedConfigStore.swift",
                "ManagedLaunchdCLI.swift",
                "ManagedRestart.swift",
                "OnboardingView.swift",
                "ServerManager.swift",
                "ServerStatusView.swift",
                "UserConfigToml.swift",
                "WebViewWrapper.swift",
                "MacDictation.swift",
                "DictationWorker.swift",
                "SpeechCatalog.swift",
            ]
        ),
        .testTarget(
            name: "PhoenixMacCoreTests",
            dependencies: ["PhoenixMacCore"],
            path: "PhoenixTests"
        ),
    ]
)
