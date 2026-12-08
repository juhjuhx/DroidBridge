import SwiftUI
import WebKit
import UniformTypeIdentifiers

/// WKWebView shell. The URL comes from the embedded Rust runtime, never a
/// hardcoded localhost string. File access uses security-scoped URLs.
struct DropBridgeView: UIViewRepresentable {
    let managementURL: URL
    @ObservedObject var runtime: DropBridgeRuntime

    func makeCoordinator() -> Coordinator { Coordinator(runtime: runtime) }

    func makeUIView(context: Context) -> WKWebView {
        let web = WKWebView()
        web.navigationDelegate = context.coordinator
        web.load(URLRequest(url: managementURL))
        return web
    }

    func updateUIView(_ web: WKWebView, context: Context) {}

    final class Coordinator: NSObject, WKNavigationDelegate {
        let runtime: DropBridgeRuntime
        init(runtime: DropBridgeRuntime) { self.runtime = runtime }

        #if DEBUG && targetEnvironment(simulator)
        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            SimulatorGeometry.capture(webView)
        }
        #endif

        func webView(_ webView: WKWebView,
                     decidePolicyFor navigationAction: WKNavigationAction,
                     decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
            // Prevent external sites from reaching the loopback management UI.
            if let url = navigationAction.request.url, url.host != "127.0.0.1" && url.host != "localhost" {
                UIApplication.shared.open(url)
                decisionHandler(.cancel)
                return
            }
            decisionHandler(.allow)
        }
    }
}

struct FilePickerButton: View {
    @ObservedObject var runtime: DropBridgeRuntime
    @State private var showingPicker = false
    var body: some View {
        Button("Choose files") { showingPicker = true }
            .sheet(isPresented: $showingPicker) {
                DocumentPicker(runtime: runtime)
            }
    }
}

struct DocumentPicker: UIViewControllerRepresentable {
    @ObservedObject var runtime: DropBridgeRuntime
    var folder = false
    func makeCoordinator() -> Coordinator { Coordinator(runtime: runtime) }

    func makeUIViewController(context: Context) -> UIDocumentPickerViewController {
        let picker = UIDocumentPickerViewController(forOpeningContentTypes: folder ? [.folder] : [.item], asCopy: false)
        picker.allowsMultipleSelection = true
        picker.delegate = context.coordinator
        return picker
    }
    func updateUIViewController(_ uiViewController: UIDocumentPickerViewController, context: Context) {}
    final class Coordinator: NSObject, UIDocumentPickerDelegate {
        let runtime: DropBridgeRuntime
        init(runtime: DropBridgeRuntime) { self.runtime = runtime }
        func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
            let runtime = self.runtime
            Task.detached(priority: .background) { runtime.enqueue(urls) }
        }
    }
}
