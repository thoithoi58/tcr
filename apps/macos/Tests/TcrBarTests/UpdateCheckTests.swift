import XCTest

@testable import TcrBarCore

final class UpdateCheckTests: XCTestCase {
    func testNewerTagIsAvailable() {
        XCTAssertEqual(UpdateCheck.state(latestTag: "v2.0.6", current: "2.0.5"), .available(version: "2.0.6"))
        // Numeric, not string, order: 10 > 9.
        XCTAssertEqual(UpdateCheck.state(latestTag: "v2.0.10", current: "2.0.9"), .available(version: "2.0.10"))
        XCTAssertEqual(UpdateCheck.state(latestTag: "v3", current: "2.9.9"), .available(version: "3"))
    }

    func testSameOrOlderTagIsUpToDate() {
        XCTAssertEqual(UpdateCheck.state(latestTag: "v2.0.5", current: "2.0.5"), .upToDate)
        XCTAssertEqual(UpdateCheck.state(latestTag: "v1.2.29", current: "2.0.5"), .upToDate)
        XCTAssertEqual(UpdateCheck.state(latestTag: "v2.0", current: "2.0.0"), .upToDate)
    }

    func testSuffixIsIgnoredAndJunkFails() {
        XCTAssertEqual(UpdateCheck.state(latestTag: "v2.0.6-rc1", current: "2.0.5"), .available(version: "2.0.6"))
        guard case .failed = UpdateCheck.state(latestTag: "nightly", current: "2.0.5") else {
            return XCTFail("a tag with no version must not read as up to date")
        }
    }

    func testFeedLocationReadsTheGhPagesFeed() {
        let feed = "https://raw.githubusercontent.com/alice/tcr/gh-pages/appcast.xml"
        let location = ReleaseFeedLocation.parse(feedURL: feed)
        XCTAssertEqual(location, ReleaseFeedLocation(owner: "alice", repo: "tcr"))
        XCTAssertEqual(
            location?.latestReleaseAPIURL?.absoluteString,
            "https://api.github.com/repos/alice/tcr/releases/latest")
    }
}
