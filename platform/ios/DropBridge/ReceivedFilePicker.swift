import SwiftUI
import UIKit

private struct FilesExport: UIViewControllerRepresentable {
    let urls: [URL]
    func makeUIViewController(context: Context) -> UIDocumentPickerViewController {
        UIDocumentPickerViewController(forExporting: urls, asCopy: true)
    }
    func updateUIViewController(_ view: UIDocumentPickerViewController, context: Context) {}
}

struct ReceivedFilePicker: View {
    let directory: URL
    @State private var files: [URL] = []
    @State private var selected: Set<URL> = []
    @State private var error: String?
    @State private var exporting = false
    @State private var sharing = false

    private var chosen: [URL] { files.filter { selected.contains($0) } }

    var body: some View {
        NavigationStack {
            List {
                if let error { Text(error) }
                else if files.isEmpty { Text("尚無可匯出的收件") }
                ForEach(files, id: \.self) { url in
                    Button {
                        if !selected.insert(url).inserted { selected.remove(url) }
                    } label: {
                        Label(url.lastPathComponent, systemImage: selected.contains(url) ? "checkmark.circle.fill" : "circle")
                    }
                }
            }
            .navigationTitle("已接收檔案")
            .toolbar {
                ToolbarItemGroup(placement: .bottomBar) {
                    Button("儲存到檔案") { exporting = true }.disabled(chosen.isEmpty)
                    Button("系統分享") { sharing = true }.disabled(chosen.isEmpty)
                }
            }
            .sheet(isPresented: $exporting) { FilesExport(urls: chosen) }
            .sheet(isPresented: $sharing) {
                NativeShareSheet(urls: chosen) { sharing = false }
            }
            .task {
                let root = directory
                do { files = try await Task.detached { try ReceivedFiles.list(in: root) }.value }
                catch { self.error = error.localizedDescription }
            }
        }
    }
}
