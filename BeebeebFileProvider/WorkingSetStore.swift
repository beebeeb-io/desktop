import Foundation
import FileProvider
import UniformTypeIdentifiers

/// Task 1697: the replica's crash-recovery state, in the shared App Group
/// container. Two things must survive extension process death:
///
/// 1. `last_anchor` — the sync anchor the enumerator last DELIVERED to the
///    system. `currentSyncAnchor` reads it when the daemon is unreachable;
///    daemon-sourced anchors overwrite it after every change batch.
/// 2. `materialized_containers` — the directory identifiers the system
///    reported as materialized (via `materializedItemsDidChange`). The
///    working-set enumerator filters changes against this set (Apple's
///    Replicated contract: "the filtering by parentItemIdentifier is better
///    done in the extension"), and without it the working set is the entire
///    dataset.
///
/// The file is a single JSON document written atomically (temp + rename) by
/// the extension only; the daemon never writes it. All pure decision helpers
/// (`anchorMonotonic`, `isParentMaterialized`, `mergeMaterialized`) are
/// static so the framing harness can test them without a real app group.
enum WorkingSetStore {
    struct State {
        var lastAnchor: String?
        var materializedContainers: Set<String>
    }

    static let fileName = "fileprovider-state.json"
    /// Version prefix of anchor/page-token payloads; mismatched versions are
    /// treated as unknown (fall back to a full enumeration) rather than
    /// guessed at.
    static let anchorVersionPrefix = "v1:"

    // MARK: - Anchor codec

    /// Encode a change-log cursor into the wire anchor. Decimal ASCII keeps it
    /// strictly ascending, lexicographically comparable, and far inside
    /// Apple's 500-byte anchor budget.
    static func encodeAnchor(_ seq: Int64) -> Data {
        Data("\(anchorVersionPrefix)\(seq)".utf8)
    }

    /// Decode an anchor into its change-log cursor. An empty anchor is
    /// genesis (0). Anything unparseable is nil — the caller answers with the
    /// `syncAnchorExpired` error so the system drops its caches and rescans
    /// (never silently re-enumerates from 0, which would double-deliver).
    static func decodeAnchor(_ data: Data) -> Int64? {
        let text = String(decoding: data, as: UTF8.self)
        if text.isEmpty {
            return 0
        }
        guard text.hasPrefix(anchorVersionPrefix) else {
            return nil
        }
        return Int64(text.dropFirst(anchorVersionPrefix.count))
    }

    /// Task 1697 review fix: the daemon speaks RAW decimal rowids ("1", "41")
    /// — but the wire anchor handed to the system must be the `v1:`-prefixed
    /// form, the only shape `decodeAnchor` accepts. Encode the daemon value
    /// at EVERY boundary where it reaches the system (finishEnumeratingChanges,
    /// currentSyncAnchor) or is persisted (recordAnchor): a raw decimal that
    /// comes back through `enumerateChanges(from:)` fails decodeAnchor →
    /// `syncAnchorExpired` → a full rescan after EVERY batch. `nil` when the
    /// daemon value is not a decimal rowid — callers must not advance the
    /// system's cursor with it.
    static func encodeDaemonAnchor(_ raw: String) -> String? {
        guard let seq = Int64(raw, radix: 10) else {
            return nil
        }
        return String(decoding: encodeAnchor(seq), as: UTF8.self)
    }

    /// Should a fresh daemon anchor replace the persisted one? Only a
    /// strictly LATER cursor advances the persisted state: an equal cursor is
    /// a no-op and an older one is daemon-side data loss (a stale anchor must
    /// never rewind the replica's view).
    static func anchorMonotonic(next: Int64, current: Int64?) -> Bool {
        guard let current else {
            return true
        }
        return next > current
    }

    // MARK: - Materialized-set filter

    /// Container identifiers that are ALWAYS treated as materialized.
    /// Task 1701: only the root container. Finder shows one root, with the
    /// person's own files and, while something is shared with them, the folder
    /// "Shared with me", an item of the daemon like any other: it is in the
    /// system's materialized set once Finder has listed it. Task 1698: the
    /// trash container joins it, a SYSTEM container (never entering the
    /// system's materialized-set enumeration), so changes parented at it are
    /// always reported.
    static func alwaysMaterializedIdentifiers() -> Set<String> {
        [
            NSFileProviderItemIdentifier.rootContainer.rawValue,
            NSFileProviderItemIdentifier.trashContainer.rawValue,
        ]
    }

    /// Apple's Replicated contract (`NSFileProviderReplicatedExtension.h`):
    /// report a change when its NEW parent is materialized; for a reparented
    /// item the test is "old OR new parent is materialized". A change whose
    /// parents are both untracked is dropped — the system drops it anyway,
    /// and the container enumeration of a LATER-materialized folder covers
    /// the gap (dataless-dir traversal re-enumerates against us).
    ///
    /// Task 1701 exception: a row with NO parent on either side is reported.
    /// In state.db `files.parent_id` is NULL for items at the vault root and
    /// for what is directly in "Shared with me"; a change with an item brings
    /// its parent from the item, so both-parents-nil is a DELETION of one of
    /// those, which carries no item payload and whose old parent is gone with
    /// the row. The root is always materialized, so report it.
    static func changeTouchesMaterialized(oldParent: String?, newParent: String?, materialized: Set<String>?) -> Bool {
        guard let materialized, !materialized.isEmpty else {
            // Fail open: an empty/unknown set means the working set is the
            // entire dataset (Apple's documented fallback) — report everything.
            return true
        }
        if oldParent == nil && newParent == nil {
            return true
        }
        let always = alwaysMaterializedIdentifiers()
        if let newParent, always.contains(newParent) || materialized.contains(newParent) {
            return true
        }
        if let oldParent, always.contains(oldParent) || materialized.contains(oldParent) {
            return true
        }
        return false
    }

    /// The folders whose changes the system wants, or nil when that is not known yet (fail-open: Apple's documented
    /// "working set is the entire dataset" fallback: every change is reported until the system named its folders).
    static func foldersForFiltering() -> Set<String>? {
        let stored = loadState().materializedContainers
        guard !stored.isEmpty else { return nil }
        listedLock.lock()
        defer { listedLock.unlock() }
        return stored.union(listed)
    }

    /// The system lists this folder: it has it from now on, and says so only later (`materializedItemsDidChange`). A
    /// change that comes in between would be passed over for good.
    static func noteListed(_ container: NSFileProviderItemIdentifier) {
        listedLock.lock()
        defer { listedLock.unlock() }
        listed.insert(container.rawValue)
    }

    private static let listedLock = NSLock()
    /// The folders the system listed since this process started.
    nonisolated(unsafe) private static var listed: Set<String> = []

    // MARK: - Persistence

    /// One load, change and save of the state at a time: the anchor and the folders are recorded by calls that run beside
    /// each other, and neither may put back what the other had before.
    private static let stateLock = NSLock()

    private static func groupContainerURL() -> URL? {
        // Mirrors XPCBridge.resolveGroupContainer; the literal must stay in
        // sync with Rust's MACOS_APP_GROUP_ID (ipc_socket.rs).
        FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: "R8352WDJJR.io.beebeeb.app.fileprovider")
    }

    static func stateURL() -> URL? {
        groupContainerURL()?.appendingPathComponent(fileName, isDirectory: false)
    }

    // Injectable-path forms below are what the harness tests exercise; the
    // no-argument forms resolve the real App Group container.

    static func load(from url: URL) -> State {
        guard let data = try? Data(contentsOf: url),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            return State(lastAnchor: nil, materializedContainers: [])
        }
        let containers = (object["materialized_containers"] as? [String] ?? []).asSet()
        let anchor = object["last_anchor"] as? String
        return State(lastAnchor: anchor, materializedContainers: containers)
    }

    /// Atomic write (`.atomic` = write-temp + rename inside Foundation) so a
    /// crash mid-write can never leave a torn state behind. Best-effort:
    /// returns false on failure, callers degrade to in-memory state.
    @discardableResult
    static func save(_ state: State, to url: URL) -> Bool {
        var object: [String: Any] = ["version": 1]
        if let anchor = state.lastAnchor {
            object["last_anchor"] = anchor
        }
        object["materialized_containers"] = state.materializedContainers.sorted()
        guard let data = try? JSONSerialization.data(withJSONObject: object, options: [.sortedKeys]) else {
            return false
        }
        do {
            try data.write(to: url, options: .atomic)
        } catch {
            return false
        }
        // Owner-only, best-effort: the file sits in the shared group
        // container next to the IPC socket and the hydrate cache.
        try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
        return true
    }

    /// dm-41: forget the anchor and the materialized filter. After a re-list (an expired anchor, a fresh state.db)
    /// the old filter would hide folders the new tree has; an empty set means "report everything".
    @discardableResult
    static func reset(at url: URL) -> Bool {
        stateLock.lock()
        defer { stateLock.unlock() }
        return save(State(lastAnchor: nil, materializedContainers: []), to: url)
    }

    static func loadState() -> State {
        guard let url = stateURL() else {
            return State(lastAnchor: nil, materializedContainers: [])
        }
        return load(from: url)
    }

    /// The stored folders become `folders` of the ones that are stored. Answers them, and whether they are others than
    /// before.
    static func setFolders(_ folders: (Set<String>) -> Set<String>) -> (folders: Set<String>, changed: Bool) {
        stateLock.lock()
        defer { stateLock.unlock() }
        var state = loadState()
        let next = folders(state.materializedContainers)
        guard next != state.materializedContainers else {
            return (next, false)
        }
        state.materializedContainers = next
        if let url = stateURL() {
            save(state, to: url)
        }
        return (next, true)
    }

    /// Record an anchor delivered to the system (or read back from the
    /// daemon), guarded by the monotonic rule. Injectable-path form first so
    /// tests never touch the real App Group container; the no-path wrapper
    /// resolves the real container.
    @discardableResult
    static func recordAnchor(_ anchor: String, to url: URL) -> Bool {
        stateLock.lock()
        defer { stateLock.unlock() }
        var state = load(from: url)
        guard let seq = decodeAnchor(Data(anchor.utf8)) else {
            return false
        }
        let current = state.lastAnchor.flatMap { decodeAnchor(Data($0.utf8)) }
        guard anchorMonotonic(next: seq, current: current) else {
            return false
        }
        state.lastAnchor = anchor
        return save(state, to: url)
    }

    @discardableResult
    static func recordAnchor(_ anchor: String) -> Bool {
        guard let url = stateURL() else {
            return false
        }
        return recordAnchor(anchor, to: url)
    }
}

private extension Array where Element == String {
    func asSet() -> Set<String> {
        Set(self)
    }
}

/// The observer we pass to the SYSTEM's materialized-set enumerator. Collects
/// the folders, which are what the filter tracks.
final class MaterializedSetCollector: NSObject, NSFileProviderEnumerationObserver {
    private let lock = NSLock()
    private var folderIdentifiers: Set<String> = []
    private(set) var nextPage: NSFileProviderPage?
    private(set) var finished = false
    private(set) var failed = false

    // Task 1697 review fix: the page-completion channel the pagination loop
    // waits on. A FRESH semaphore per page: a stale signal from a page whose
    // wait timed out can never release a later page's wait.
    private var pageCompletion: DispatchSemaphore?

    /// The folders among everything the system holds of the domain, and whether it named them all: a page that does not
    /// come within 5 seconds, an error, or more than a minute of pages ends it early.
    ///
    /// The roles are REVERSED on this enumerator (Apple, NSFileProviderManager.h): WE call enumerateItems on the system's
    /// enumerator and observe what it reports. Start from an empty page per the header (the sort-page constants do not
    /// apply).
    static func folders(of enumerator: NSFileProviderEnumerator) -> (folders: Set<String>, complete: Bool) {
        let collector = MaterializedSetCollector()
        let end = DispatchTime.now() + .seconds(60)
        var page = NSFileProviderPage(Data())
        while DispatchTime.now() < end {
            // Page completion is signalled by the COLLECTOR when the system's finish callback lands, NOT when
            // `enumerateItems(for:startingAt:)` returns: delivery is asynchronous.
            collector.beginPage()
            let asked = page
            DispatchQueue.global(qos: .utility).async {
                enumerator.enumerateItems(for: collector, startingAt: asked)
            }
            guard collector.waitPageCompletion(timeout: .seconds(5)) == .success else {
                break
            }
            guard let next = collector.nextPage, !collector.finished else {
                return (collector.collectedFolderIdentifiers(), !collector.failed)
            }
            page = next
        }
        return (collector.collectedFolderIdentifiers(), false)
    }

    /// Arms the wait for the CURRENT page. Call before dispatching
    /// `enumerateItems(for:startingAt:)`.
    func beginPage() {
        pageCompletion = DispatchSemaphore(value: 0)
    }

    /// Blocks until the system reports the page complete
    /// (`finishEnumerating(upTo:)` / `finishEnumeratingWithError`) or the
    /// timeout elapses. Without a begun page this reports `.timedOut`.
    func waitPageCompletion(timeout: DispatchTimeInterval) -> DispatchTimeoutResult {
        pageCompletion?.wait(timeout: .now() + timeout) ?? .timedOut
    }

    /// Deliverer-side hook: state is published FIRST so the woken waiter
    /// observes a consistent page result (the signal/wait edge provides the
    /// memory ordering).
    private func signalPageCompletion() {
        pageCompletion?.signal()
    }

    func didEnumerate(_ items: [NSFileProviderItem]) {
        lock.lock()
        defer { lock.unlock() }
        for item in items where item.contentType?.conforms(to: .folder) == true {
            folderIdentifiers.insert(item.itemIdentifier.rawValue)
        }
    }

    func finishEnumerating(upTo nextPage: NSFileProviderPage?) {
        self.nextPage = nextPage
        finished = nextPage == nil
        signalPageCompletion()
    }

    func finishEnumeratingWithError(_ error: Error) {
        // Not every folder was named: `folders(of:)` says so, and the ones known before are kept.
        failed = true
        finished = true
        nextPage = nil
        signalPageCompletion()
    }

    func collectedFolderIdentifiers() -> Set<String> {
        lock.lock()
        defer { lock.unlock() }
        return folderIdentifiers
    }
}

/// The readings of the system's materialized set, one at a time. The system tells of every change of it, thousands of them
/// while a folder is copied in, and each reading goes through the whole set: the calls of one second, and those that come
/// during a reading, share the next one.
final class MaterializedRuns: @unchecked Sendable {
    private let lock = NSLock()
    private var waiting: [() -> Void] = []
    private var running = false

    /// `done` is called after a reading that began after this call.
    func ask(_ done: @escaping () -> Void, read: @escaping () -> Void) {
        lock.lock()
        waiting.append(done)
        let starts = !running
        running = true
        lock.unlock()
        if starts {
            next(read)
        }
    }

    private func next(_ read: @escaping () -> Void) {
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 1) { [self] in
            lock.lock()
            let served = waiting
            waiting = []
            lock.unlock()
            read()
            served.forEach { $0() }
            lock.lock()
            let again = !waiting.isEmpty
            running = again
            lock.unlock()
            if again {
                next(read)
            }
        }
    }
}
