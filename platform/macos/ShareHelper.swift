import AppKit

// Public-system share handoff. Outcome is reported by the OS delegate when
// available; otherwise DropBridge records UNKNOWN_OUTCOME. This is never a
// claim that DropBridge performed an AirDrop protocol transfer.
final class ShareDelegate: NSObject, NSSharingServiceDelegate {
    func sharingService(_ sharingService: NSSharingService,
                        didShareItems items: [Any]) {
        exit(0)
    }
    func sharingService(_ sharingService: NSSharingService,
                        didFailToShareItems items: [Any], error: Error) {
        let failure = error as NSError
        exit(failure.domain == NSCocoaErrorDomain && failure.code == NSUserCancelledError ? 5 : 4)
    }
}

let paths = Array(CommandLine.arguments.dropFirst())
guard !paths.isEmpty else { exit(2) }
let items: [Any] = paths.map { URL(fileURLWithPath: $0) }
let app = NSApplication.shared
app.setActivationPolicy(.accessory)
app.activate(ignoringOtherApps: true)
if paths == ["--pick-files"] || paths == ["--pick-folder"] {
    let picker = NSOpenPanel()
    let folder = paths == ["--pick-folder"]
    picker.allowsMultipleSelection = !folder
    picker.canChooseDirectories = folder
    picker.canChooseFiles = !folder
    let selected = picker.runModal() == .OK ? picker.urls.map { $0.path } : []
    FileHandle.standardOutput.write(try JSONEncoder().encode(selected))
    exit(0)
}
guard let service = NSSharingService(named: .sendViaAirDrop), service.canPerform(withItems: items) else { exit(3) }
let delegate = ShareDelegate()
service.delegate = delegate
withExtendedLifetime(delegate) {
    service.perform(withItems: items)
    app.run()
}
