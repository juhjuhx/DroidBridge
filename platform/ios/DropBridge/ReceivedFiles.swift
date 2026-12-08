import Foundation

enum ReceivedFiles {
    static func list(in directory: URL) throws -> [URL] {
        let keys: Set<URLResourceKey> = [.isRegularFileKey, .isSymbolicLinkKey]
        let privateNames: Set<String> = ["consent-history.lock", "consent-history.jsonl", "dropbridge-settings.json"]
        return try FileManager.default.contentsOfDirectory(at: directory,
            includingPropertiesForKeys: Array(keys), options: .skipsHiddenFiles).filter { url in
            guard !privateNames.contains(url.lastPathComponent) else { return false }
            let facts = try url.resourceValues(forKeys: keys)
            return facts.isRegularFile == true && facts.isSymbolicLink != true
        }.sorted { $0.lastPathComponent.localizedStandardCompare($1.lastPathComponent) == .orderedAscending }
    }
}
