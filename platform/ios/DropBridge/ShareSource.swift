import Foundation

struct ShareSource: Decodable, Identifiable {
    let id: String
    let name: String
    let local_path: String?

    static func list() throws -> [ShareSource] {
        guard let pointer = dropbridge_sources_json() else { throw CocoaError(.fileReadUnknown) }
        defer { dropbridge_free_string(pointer) }
        return try JSONDecoder().decode([ShareSource].self, from: Data(String(cString: pointer).utf8))
            .filter { $0.local_path != nil }
            .sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }
}

private final class HeldSource {
    let url: URL
    let handle: UnsafeMutableRawPointer

    init(_ source: ShareSource) throws {
        guard let path = source.local_path,
              let handle = source.id.withCString({ dropbridge_retain_source($0) }) else {
            throw CocoaError(.fileNoSuchFile)
        }
        self.url = URL(fileURLWithPath: path)
        self.handle = handle
    }

    deinit { dropbridge_release_source(handle) }
}

final class ShareBatch: Identifiable {
    private let held: [HeldSource]
    var urls: [URL] { held.map { $0.url } }

    init(_ sources: [ShareSource]) throws {
        guard !sources.isEmpty else { throw CocoaError(.fileNoSuchFile) }
        held = try sources.map(HeldSource.init)
    }
}
