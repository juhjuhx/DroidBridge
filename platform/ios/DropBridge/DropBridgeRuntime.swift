import Foundation
import Combine

final class DropBridgeRuntime: ObservableObject {
    @Published private(set) var managementURL: URL?
    @Published private(set) var errorMessage: String?

    let receivedDirectory: URL

    init(dataDirectory: URL? = nil) {
        let defaultDirectory = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("DropBridge")
        let root = dataDirectory ?? defaultDirectory
        receivedDirectory = root.appendingPathComponent("received", isDirectory: true)
        let dataDir = root.path
        try? FileManager.default.createDirectory(atPath: dataDir, withIntermediateDirectories: true)
        guard let startup = dataDir.withCString({ dropbridge_start($0, 0) }) else {
            errorMessage = "Native runtime returned no startup result"
            return
        }
        defer { dropbridge_free_string(startup) }
        let text = String(cString: startup)
        guard let data = text.data(using: .utf8),
              let value = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            errorMessage = "Invalid native startup result"
            return
        }
        if let error = value["error"] as? String {
            errorMessage = error
            return
        }
        guard let url = value["managementUrl"] as? String, let parsed = URL(string: url) else {
            errorMessage = "Missing management URL"
            return
        }
        managementURL = parsed
    }

    @Published var importMessage: String?

    func enqueue(_ urls: [URL]) {
        var failures: [String] = []
        for url in urls {
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            do {
                let folder = try url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory == true
                let name = url.lastPathComponent + (folder ? ".zip" : "")
                var coordinationError: NSError?
                var result: Result<Void, Error>?
                NSFileCoordinator().coordinate(readingItemAt: url, options: folder ? .forUploading : [],
                                                error: &coordinationError) { readable in
                    result = Result { try self.stage(readable, name: name) }
                }
                if let coordinationError { throw coordinationError }
                guard let result else { throw CocoaError(.fileReadUnknown) }
                try result.get()
            } catch {
                failures.append("\(url.lastPathComponent)：\(error.localizedDescription)")
            }
        }
        if !failures.isEmpty {
            let message = failures.joined(separator: "\n")
            DispatchQueue.main.async { self.importMessage = message }
        }
    }

    private func response(_ pointer: UnsafeMutablePointer<CChar>?) throws -> [String: Any] {
        guard let pointer else { throw CocoaError(.fileWriteUnknown) }
        defer { dropbridge_free_string(pointer) }
        let data = Data(String(cString: pointer).utf8)
        guard let body = try JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            throw CocoaError(.fileWriteUnknown)
        }
        if let message = body["error"] as? String {
            throw NSError(domain: "DropBridge", code: 1, userInfo: [NSLocalizedDescriptionKey: message])
        }
        return body
    }

    private func stage(_ url: URL, name: String) throws {
        let size = try url.resourceValues(forKeys: [.fileSizeKey]).fileSize ?? 0
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        let begin = try response(dropbridge_stage_begin(name, UInt64(size)))
        guard let id = begin["id"] as? String else { throw CocoaError(.fileWriteUnknown) }
        do {
            while let chunk = try handle.read(upToCount: 65536), !chunk.isEmpty {
                _ = try chunk.withUnsafeBytes { raw in
                    try response(dropbridge_stage_append(id, raw.bindMemory(to: UInt8.self).baseAddress, UInt(chunk.count)))
                }
            }
            guard try response(dropbridge_stage_finish(id))["sourceId"] is String else {
                throw CocoaError(.fileWriteUnknown)
            }
        } catch {
            if let reply = dropbridge_stage_abort(id) { dropbridge_free_string(reply) }
            throw error
        }
    }

    deinit {
        dropbridge_stop()
    }
}
