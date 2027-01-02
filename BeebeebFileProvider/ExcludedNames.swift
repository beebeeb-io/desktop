import FileProvider
import Foundation

// A file whose name the app never sends is answered `excludedFromSync`, and the system offers it again only when
// its metadata changes on disk (NSFileProviderError.h). When the app's list of names gets shorter, the files that
// were left out before are in the folder and still not synced.
//
// Owns: asking the system once per version of that list to offer every excluded item again. A name that is still
// on the list gets the same answer as before, and the file stays on disk.
// Must not: decide which names are sent (the app does: `engine_bridge/ignored_names.rs`).
enum ExcludedNames {
    /// The version of the app's list of names. Goes up by one when a name is taken off the list; not the app's version.
    static let rule = 1

    private static let lock = NSLock()
    /// The domains the system is being asked for now.
    nonisolated(unsafe) private static var asking: Set<String> = []

    private static func key(_ domain: String) -> String {
        "excluded-names-rule.\(domain)"
    }

    /// The app answered: ask the system for `domain`, unless this version was asked for already. It is remembered only
    /// once the call succeeded, so a call that failed is made again at the next answer.
    static func offerAgain(
        domain: String,
        store: UserDefaults = .standard,
        resolve: (NSError, @escaping (Error?) -> Void) -> Void
    ) {
        lock.lock()
        let due = store.integer(forKey: key(domain)) != rule && asking.insert(domain).inserted
        lock.unlock()
        guard due else { return }
        resolve(NSFileProviderError(.excludedFromSync) as NSError) { error in
            lock.lock()
            defer { lock.unlock() }
            asking.remove(domain)
            if error == nil {
                store.set(rule, forKey: key(domain))
            }
        }
    }

    static func offerAgain(in domain: NSFileProviderDomain) {
        guard let manager = NSFileProviderManager(for: domain) else { return }
        offerAgain(domain: domain.identifier.rawValue) { resolved, done in
            manager.signalErrorResolved(resolved) { error in
                if let error {
                    ExtensionLog.signalErrorResolvedFailed(error)
                }
                done(error)
            }
        }
    }
}
