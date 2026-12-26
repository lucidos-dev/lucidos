import Foundation
import ShellCore

/// The server origin, and the only thing the shell stores.
enum SavedServer {
    private static let key = "server"

    static func read() -> ServerOrigin? {
        UserDefaults.standard.string(forKey: key).flatMap { ServerOrigin($0) }
    }

    static func save(_ origin: ServerOrigin) {
        UserDefaults.standard.set(origin.description, forKey: key)
    }

    static func forget() {
        UserDefaults.standard.removeObject(forKey: key)
    }
}
