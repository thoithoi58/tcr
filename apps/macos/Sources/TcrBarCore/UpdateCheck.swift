import Foundation

/// The fork's update check: TcrBar is built from source (README § "Build TcrBar
/// yourself"), so there is nothing to download and install. The check only
/// compares the newest GitHub release's tag with the running version.
public enum UpdateCheck {
    /// `.available` only when `latestTag` is strictly newer than `current`.
    public static func state(latestTag: String, current: String) -> UpdateState {
        let latest = numbers(latestTag)
        guard !latest.isEmpty else { return .failed("unreadable release tag \(latestTag)") }
        return isNewer(latest, than: numbers(current))
            ? .available(version: latest.map(String.init).joined(separator: "."))
            : .upToDate
    }

    /// `v2.0.10` → `[2, 0, 10]`. Stops at the first non-numeric part, so a
    /// `-rc1` suffix is ignored rather than misread.
    static func numbers(_ version: String) -> [Int] {
        let trimmed = version.hasPrefix("v") ? String(version.dropFirst()) : version
        var out: [Int] = []
        for part in trimmed.split(separator: ".") {
            guard let n = Int(part.prefix(while: \.isNumber)) else { break }
            out.append(n)
            if part.contains(where: { !$0.isNumber }) { break }
        }
        return out
    }

    static func isNewer(_ a: [Int], than b: [Int]) -> Bool {
        for i in 0..<max(a.count, b.count) {
            let x = i < a.count ? a[i] : 0
            let y = i < b.count ? b[i] : 0
            if x != y { return x > y }
        }
        return false
    }
}
