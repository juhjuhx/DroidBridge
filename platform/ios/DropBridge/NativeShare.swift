import SwiftUI
import UIKit

/// iOS native share handoff using the same authorized source registry as the
/// WebUI. Outcome is UNKNOWN_OUTCOME: UIActivityViewController gives no
/// reliable receipt that an AirDrop transfer actually completed.
struct NativeShareSheet: UIViewControllerRepresentable {
    let urls: [URL]
    let onFinish: () -> Void

    func makeUIViewController(context: Context) -> UIActivityViewController {
        let controller = UIActivityViewController(activityItems: urls, applicationActivities: nil)
        controller.completionWithItemsHandler = { _, _, _, _ in onFinish() }
        return controller
    }

    func updateUIViewController(_ uiViewController: UIActivityViewController, context: Context) {}
}

struct StagedSharePicker: View {
    @State private var sources: [ShareSource] = []
    @State private var selected: Set<String> = []
    @State private var batch: ShareBatch?
    @State private var error: String?

    var body: some View {
        NavigationStack {
            List {
                if let error { Text(error) }
                if sources.isEmpty { Text("尚無待傳檔案") }
                ForEach(sources) { source in
                    Button {
                        if !selected.insert(source.id).inserted { selected.remove(source.id) }
                    } label: {
                        Label(source.name, systemImage: selected.contains(source.id) ? "checkmark.circle.fill" : "circle")
                    }
                }
            }
            .navigationTitle("分享待傳檔案")
            .toolbar {
                Button("系統分享") {
                    do { batch = try ShareBatch(sources.filter { selected.contains($0.id) }) }
                    catch { self.error = error.localizedDescription }
                }.disabled(selected.isEmpty)
            }
            .sheet(item: $batch) { held in
                NativeShareSheet(urls: held.urls) { batch = nil }
            }
            .task {
                do { sources = try ShareSource.list() }
                catch { self.error = error.localizedDescription }
            }
        }
    }
}
