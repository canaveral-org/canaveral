import XCTest

final class SignInTests: XCTestCase {
    @MainActor
    func testSignInShowsAnAppInLightAndDark() throws {
        let environment = ProcessInfo.processInfo.environment
        let address = try XCTUnwrap(environment["CANAVERAL_TEST_ADDRESS"])
        let account = try XCTUnwrap(environment["CANAVERAL_TEST_ACCOUNT"])
        for appearance in ["light", "dark"] {
            let app = XCUIApplication()
            app.launchArguments = ["--ui-test", "--\(appearance)"]
            app.launchEnvironment = [
                "CANAVERAL_TEST_ADDRESS": address, "CANAVERAL_TEST_ACCOUNT": account,
            ]
            app.launch()
            let password = app.secureTextFields["password"]
            XCTAssertTrue(password.waitForExistence(timeout: 20))
            app.buttons["Sign in"].tap()
            XCTAssertTrue(app.staticTexts.matching(
                NSPredicate(format: "label CONTAINS %@", "Fixture board")
            ).firstMatch.waitForExistence(timeout: 20))
            let attachment = XCTAttachment(screenshot: app.screenshot())
            attachment.name = "Apps-\(appearance)"
            attachment.lifetime = .keepAlways
            add(attachment)
            app.terminate()
        }
    }
}
