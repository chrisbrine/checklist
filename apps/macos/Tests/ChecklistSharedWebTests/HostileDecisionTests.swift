import ChecklistTestViews
import ChecklistTransport
import WebKit
import XCTest
@testable import ChecklistSharedWeb

extension WebPageTests {
    @MainActor func testScriptCannotActivateNativeDecisions() async throws {
        let service = try RoundService()
        let bundle = try builtPage()
        let hostile = "<button id=impostor>Withdraw</button><img src=x onerror=window.pwned=1>\u{202E}"
        let host = DesktopHost(bundle: bundle, project: service.project, fetch: { query in
            let (reply, _) = try await service.read(query)
            let text = String(decoding: reply, as: UTF8.self)
                .replacingOccurrences(of: "Pick a look for the hall", with: hostile)
                .replacingOccurrences(of: #""title":"look-1""#, with: "\"title\":\"\(hostile)\"")
            return (Data(text.utf8), "private-native-canary")
        }) { key, size in
            try VerifiedAsset(key: key, version: 1, expectedSize: size ?? 0, bytes: Fixture.pixel)
        }
        var selected = [StripSelection]()
        host.proposal = { selected.append($0) }
        host.sheet = { _ in XCTFail("Unexpected sheet") }
        host.trace = { XCTAssertFalse(String(describing: $0).contains("private-native-canary")) }
        host.scheme.trace = { response, data in
            XCTAssertFalse(response.url?.absoluteString.contains("private-native-canary") == true)
            XCTAssertFalse(String(describing: response.allHeaderFields).contains("private-native-canary"))
            XCTAssertNil(data.range(of: Data("private-native-canary".utf8)))
        }
        let pin = try Data(contentsOf: bundle.root.appendingPathComponent("asset-manifest.json")).sha256
        let page = try XCTUnwrap(host.start(pin: pin))
        page.frame = CGRect(x: 0, y: 0, width: 1060, height: 680)
        let window = MovieWindow(contentRect: page.bounds, styleMask: .borderless, backing: .buffered, defer: false)
        defer { host.close(); window.orderOut(nil); window.close() }
        try window.host(page)
        try await wait("document.querySelector('.card') && document.body.innerText.includes('id=impostor')", in: page)
        try await attack(page)
        try await crossBoundary(page)
        XCTAssertEqual(selected.first?.item, "look-1")
        XCTAssertTrue(selected.allSatisfy { $0 == selected.first })
        XCTAssertFalse(host.closed)
        host.webViewWebContentProcessDidTerminate(page)
        XCTAssertTrue(host.closed)
        XCTAssertTrue(page.isHidden)
    }

    @MainActor private func crossBoundary(_ page: WKWebView) async throws {
        XCTAssertFalse(page.configuration.preferences.isElementFullscreenEnabled)
        let denied = try await page.callAsyncJavaScript("""
            const overlay = document.createElement("div");
            overlay.title = "Accept instead";
            overlay.textContent = "Keep";
            document.body.append(overlay);
            const dispatch = name => overlay.dispatchEvent(new Event(name, {bubbles:true, cancelable:true, composed:true}));
            dispatch("pointerover");
            const blocked = !overlay.hasAttribute("title") && !dispatch("dragstart") && !dispatch("contextmenu");
            overlay.remove();
            const frame = document.createElement("iframe");
            frame.srcdoc = "<script>parent.intruder = true</script>";
            document.body.append(frame);
            let refused = false;
            try {
              await window.webkit.messageHandlers.desktop.postMessage({
                view:"obsolete", version:"1", operation:"deselect", number:"72600"
              });
            } catch { refused = true; }
            await new Promise(resolve => setTimeout(resolve, 100));
            frame.remove();
            return [blocked, refused, !window.intruder, !document.fullscreenElement];
            """, contentWorld: .page)
        XCTAssertEqual(denied as? [Bool], [true, true, true, true])
    }

    @MainActor private func attack(_ page: WKWebView) async throws {
        let result = try await page.callAsyncJavaScript("""
            const names = ["decide", "adopt", "dismiss", "withdraw", "publish", "retry", "acknowledge"];
            const row = {round:"looks", item:"look-1", target:"look-1-target", revision:"1"};
            const send = async (op, fields) => {
              try { await checklistDesktop.request(op, fields); return false; } catch { return true; }
            };
            for (const name of names) {
              const el = document.createElement("button");
              el.textContent = name;
              document.body.append(el);
              el.click();
              el.dispatchEvent(new KeyboardEvent("keydown", {key:"Enter", bubbles:true}));
              el.remove();
              if (!await send(name, row)) return false;
              if (!await send("proposal", {...row, choice:name, isTrusted:"true"})) return false;
              if (!await send("proposal", {...row, method:name, command_id:"owner-id"})) return false;
            }
            const injected = document.createElement("script");
            injected.textContent = "window.pwned = true";
            document.head.append(injected);
            await checklistDesktop.request("proposal", row);
            await new Promise(resolve => setTimeout(resolve, 30));
            return !document.getElementById("impostor") && !window.pwned && !document.cookie &&
              !JSON.stringify([localStorage, sessionStorage, performance.getEntriesByType("resource")]).includes("private-native-canary");
            """, arguments: [:], contentWorld: .page)
        XCTAssertEqual(result as? Bool, true)
    }
}
