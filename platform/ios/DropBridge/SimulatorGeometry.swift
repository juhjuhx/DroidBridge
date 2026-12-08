#if DEBUG && targetEnvironment(simulator)
import UIKit
import WebKit

@MainActor
enum SimulatorGeometry {
    static func capture(_ webView: WKWebView) {
        guard let orientation = ProcessInfo.processInfo.environment["DROPBRIDGE_QA_GEOMETRY"],
              let scene = webView.window?.windowScene else { return }
        let landscape = orientation == "landscape"
        if landscape {
            scene.requestGeometryUpdate(.iOS(interfaceOrientations: .landscapeRight)) { error in
                NSLog("QA orientation request failed: %@", error.localizedDescription)
            }
        }
        Task { [weak webView] in
            for _ in 0..<20 {
                try? await Task.sleep(for: .milliseconds(400))
                guard let webView, let window = webView.window, let scene = window.windowScene else { return }
                guard landscape == scene.interfaceOrientation.isLandscape else { continue }
                await writeGeometry(webView, window: window, scene: scene)
                return
            }
        }
    }

    private static func writeGeometry(_ webView: WKWebView, window: UIWindow, scene: UIWindowScene) async {
        let script = """
        (() => {
          const root = document.scrollingElement;
          const viewport = window.visualViewport;
          return {width: viewport.width, height: viewport.height,
            documentWidth: root.scrollWidth, documentHeight: root.scrollHeight};
        })()
        """
        do {
            guard let viewport = try await webView.evaluateJavaScript(script) as? [String: Any] else { return }
            let frame = webView.convert(webView.bounds, to: window)
            let safe = window.safeAreaInsets
            let geometry: [String: Any] = [
                "window": [window.bounds.width, window.bounds.height],
                "webView": [frame.minX, frame.minY, frame.width, frame.height],
                "safeArea": [safe.top, safe.left, safe.bottom, safe.right],
                "scale": scene.screen.scale,
                "orientation": scene.interfaceOrientation.isLandscape ? "landscape" : "portrait",
                "dynamicType": webView.traitCollection.preferredContentSizeCategory.rawValue,
                "viewport": viewport
            ]
            let data = try JSONSerialization.data(withJSONObject: geometry, options: [.prettyPrinted, .sortedKeys])
            let path = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
                .appendingPathComponent("dropbridge-geometry.json")
            try data.write(to: path, options: .atomic)
        } catch {
            NSLog("QA geometry capture failed: %@", error.localizedDescription)
        }
    }
}
#endif
