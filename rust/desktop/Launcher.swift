import AppKit

// Finder delivers URLs as Apple events. Keep each URL in a single argv element.
final class Launcher: NSObject, NSApplicationDelegate {
    private var started = false

    func application(_ application: NSApplication, open urls: [URL]) {
        guard urls.count == 1, let url = urls.first,
              url.scheme?.lowercased() == "moonlightswitch" else {
            application.terminate(nil)
            return
        }
        start(["--url", url.absoluteString])
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        // Launch Services delivers the initial open event before this callback.
        if !started { start([]) }
    }

    private func start(_ args: [String]) {
        guard !started else { return }
        started = true
        let process = Process()
        process.executableURL = Bundle.main.bundleURL
            .appendingPathComponent("Contents/MacOS/artemis-desktop")
        process.arguments = args
        do { try process.run() }
        catch { NSAlert(error: error).runModal() }
        NSApplication.shared.terminate(nil)
    }
}

let launcher = Launcher()
let app = NSApplication.shared
app.delegate = launcher
app.run()
