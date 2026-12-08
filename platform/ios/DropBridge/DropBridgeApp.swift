import SwiftUI

@main
struct DropBridgeApp: App {
    @StateObject private var runtime = DropBridgeRuntime()
    @State private var showingPicker = false
    @State private var pickingFolder = false
    @State private var showingReceived = false
    @State private var showingShare = false

    var body: some Scene {
        WindowGroup {
            NavigationStack {
                Group {
                    if let url = runtime.managementURL {
                        DropBridgeView(managementURL: url, runtime: runtime)
                    } else if let error = runtime.errorMessage {
                        VStack(spacing: 12) {
                            Text("DropBridge failed to start").font(.headline)
                            Text(error).font(.caption).foregroundStyle(.secondary)
                        }.padding()
                    } else {
                        ProgressView("Starting DropBridge…")
                    }
                }
                .sheet(isPresented: $showingPicker) {
                    DocumentPicker(runtime: runtime, folder: pickingFolder)
                }
                .sheet(isPresented: $showingReceived) {
                    ReceivedFilePicker(directory: runtime.receivedDirectory)
                }
                .sheet(isPresented: $showingShare) {
                    StagedSharePicker()
                }
                .alert("Import", isPresented: Binding(get: { runtime.importMessage != nil },
                    set: { if !$0 { runtime.importMessage = nil } })) {
                    Button("OK") { runtime.importMessage = nil }
                } message: { Text(runtime.importMessage ?? "") }
                .toolbar {
                    ToolbarItem(placement: .primaryAction) {
                        Menu("Import") {
                            Button("Files") { pickingFolder = false; showingPicker = true }
                            Button("Folder") { pickingFolder = true; showingPicker = true }
                        }
                    }
                    ToolbarItem(placement: .navigationBarTrailing) {
                        Menu("分享與匯出") {
                            Button("已接收檔案") { showingReceived = true }
                            Button("分享待傳檔案") { showingShare = true }
                        }
                    }
                }
            }
        }
    }
}
