import AppKit
import Combine
import SwiftUI
import TcrBarCore

/// The update check, owned by the app the same way `poller` / `server` / `loginItem` /
/// `accounts` are: one instance created in `TcrBarApp` and handed down. Not a
/// singleton — a singleton would start checking in the PNG-render harness too,
/// which is a process that only asked for bitmaps.
///
/// This fork publishes no TcrBar download (README § "Build TcrBar yourself"), so
/// there is nothing to install: Sparkle read a feed of upstream's builds and offered
/// 1.2.29 to a 2.0.5 install. The check now reads the newest GitHub release of the
/// repository in `SUFeedURL` (``ReleaseFeedLocation``) and, when it is newer, tells
/// the user (``UpdateCheck``).
@MainActor
final class Updater: ObservableObject {
    /// False while a check is in flight, so the button is disabled rather than
    /// silently no-op — the same rule the rest of this panel follows.
    @Published private(set) var canCheckForUpdates = true
    /// The outcome of the last completed check. Starts `.unknown`: see
    /// ``UpdateState`` for why that is the honest starting value.
    @Published private(set) var updateState: UpdateState = .unknown

    private let location = ReleaseFeedLocation.from(bundle: .main)
    private let client = GitHubReleaseClient(version: AppBuild.shortVersion)
    private var timer: Timer?
    /// The newest release's GitHub page, from the last successful check.
    private var latestPage: URL?

    /// `startingUpdater: false` exists for the render harness and the probes: no
    /// network, no timer, no window.
    init(startingUpdater: Bool = true) {
        guard startingUpdater else { return }
        Task { await check() }
        // Once a day, as Sparkle's automatic check did. Unauthenticated GitHub
        // allows 60 calls an hour, so this cannot run into the limit.
        timer = Timer.scheduledTimer(withTimeInterval: 24 * 60 * 60, repeats: true) { [weak self] _ in
            Task { @MainActor in await self?.check() }
        }
    }

    /// A render-harness/test seam: sets ``updateState`` directly.
    func setUpdateStateForPreview(_ state: UpdateState) {
        updateState = state
    }

    /// The user-initiated check: checks, then always says what it found.
    ///
    /// `ignoringOtherApps: true` because this app is `LSUIElement` and the caller
    /// is a control in the popover that closed on the click; without it the alert
    /// opens behind whatever the user is looking at.
    func checkForUpdates() {
        Task {
            await check()
            NSApp.activate(ignoringOtherApps: true)
            showResult()
        }
    }

    private func check() async {
        guard canCheckForUpdates else { return }
        canCheckForUpdates = false
        defer { canCheckForUpdates = true }
        guard let url = location?.latestReleaseAPIURL, let current = AppBuild.shortVersion else {
            updateState = .failed("this build has no release repository or version to compare")
            return
        }
        do {
            let latest = try await client.fetchRelease(at: url)
            latestPage = latest.htmlURL
            updateState = UpdateCheck.state(latestTag: latest.tagName, current: current)
        } catch let error as ReleaseFetchError {
            updateState = .failed(Self.describe(error))
        } catch {
            updateState = .failed(error.localizedDescription)
        }
    }

    /// Worded like the app's other alerts (`QuitConfirmation`): the title is the
    /// question or the result, then one sentence on what it costs.
    private func showResult() {
        let alert = NSAlert()
        let current = AppBuild.shortVersion ?? "unknown"
        switch updateState {
        case .available(let version):
            alert.messageText = "Update TcrBar to \(version)?"
            alert.informativeText =
                "You have \(current). Rebuilding restarts the proxy, so every live session "
                + "loses its prompt cache."
            alert.addButton(withTitle: "What's New")
            alert.addButton(withTitle: "Later")
            if alert.runModal() == .alertFirstButtonReturn, let latestPage {
                NSWorkspace.shared.open(latestPage)
            }
            return
        case .upToDate:
            alert.messageText = "TcrBar is up to date"
            alert.informativeText = "\(current) is the newest release."
        case .failed(let reason):
            alert.alertStyle = .warning
            alert.messageText = "Can't check for updates"
            let sentence = reason.prefix(1).uppercased() + reason.dropFirst()
            alert.informativeText = sentence.hasSuffix(".") ? sentence : sentence + "."
        case .unknown:
            return
        }
        alert.runModal()
    }

    private static func describe(_ error: ReleaseFetchError) -> String {
        switch error {
        case .notFound: return "this repository has no published release yet"
        case .rateLimited: return "GitHub's rate limit is spent; try again within the hour"
        case .network(let message): return message
        case .unexpectedStatus(let code): return "GitHub answered HTTP \(code)"
        }
    }
}
