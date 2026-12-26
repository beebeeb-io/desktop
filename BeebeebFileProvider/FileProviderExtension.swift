import FileProvider
import Foundation
import UniformTypeIdentifiers

final class FileProviderExtension: NSObject, NSFileProviderReplicatedExtension {
    private let ipc = XPCBridge()
    private let domain: NSFileProviderDomain
    /// Task 1698 (error truth): a transient failure reported to the system
    /// leaves the replica throttled until we signal the error resolved after a
    /// successful operation (see `TransientErrorTracker`).
    private let transientErrors = TransientErrorTracker()

    required init(domain: NSFileProviderDomain) {
        self.domain = domain
        super.init()
    }

    /// Task 1698: remember a transient failure so the next success can clear
    /// the system's throttling for it. Called from every completion path that
    /// reports an error to the system.
    private func noteFailure(_ error: Error) {
        let nsError = error as NSError
        if nsError.domain == NSFileProviderErrorDomain,
           nsError.code == NSFileProviderError.serverUnreachable.rawValue {
            transientErrors.record(nsError)
        }
    }

    /// Task 1698: after a successful operation, tell the system that the
    /// previously reported transient error (if any) is resolved. Best-effort:
    /// the signal only cancels throttling; a failure to send it is harmless.
    private func signalErrorResolvedIfPending() {
        guard let pending = transientErrors.takePending() else {
            return
        }
        NSFileProviderManager(for: domain)?.signalErrorResolved(pending) { error in
            if let error {
                ExtensionLog.signalErrorResolvedFailed(error)
            }
        }
    }

    func item(
        for identifier: NSFileProviderItemIdentifier,
        request: NSFileProviderRequest,
        completionHandler: @escaping (NSFileProviderItem?, Error?) -> Void
    ) -> Progress {
        let progress = Progress(totalUnitCount: 1)
        do {
            // Task 1701: no synthetic namespace lookup any more — every
            // identifier is either the root (answered locally by
            // `XPCBridge.item`), the trash container (a SYSTEM container,
            // answered locally — task 1698), or a real item served by the
            // daemon. A stale cached namespace identifier from a pre-1701
            // replica now fails the daemon lookup honestly instead of
            // resurrecting a folder that no longer exists.
            let model = try ipc.item(identifier: identifier)
            completionHandler(FileProviderItem(model: model), nil)
            signalErrorResolvedIfPending()
        } catch {
            noteFailure(error)
            completionHandler(nil, error)
        }
        progress.completedUnitCount = 1
        return progress
    }

    func enumerator(
        for containerItemIdentifier: NSFileProviderItemIdentifier,
        request: NSFileProviderRequest
    ) throws -> NSFileProviderEnumerator {
        FileProviderEnumerator(containerIdentifier: containerItemIdentifier, ipc: ipc, domain: domain)
    }

    func fetchContents(
        for itemIdentifier: NSFileProviderItemIdentifier,
        version requestedVersion: NSFileProviderItemVersion?,
        request: NSFileProviderRequest,
        completionHandler: @escaping (URL?, NSFileProviderItem?, Error?) -> Void
    ) -> Progress {
        // Task 1670 issue 3: this used to be `Progress(totalUnitCount: 1)`
        // that was never updated -- and the whole download ran synchronously
        // BEFORE `fetchContents` returned, so Finder never even received the
        // Progress object. Now the work runs on a background queue, the
        // Progress is returned immediately, its units are plaintext BYTES
        // (switched over as soon as the daemon reports the real size), and
        // cancelling it cancels the daemon request.
        //
        // It starts INDETERMINATE: Apple documents `Progress.isIndeterminate`
        // as true when `totalUnitCount` or `completedUnitCount` is less than
        // zero (or both are zero), so `totalUnitCount = -1` is the documented
        // way to say "size not known yet". A placeholder of 1 would render as
        // a determinate 0% bar for as long as the size stays unknown (an old
        // daemon sends no progress frames at all). Apple documents no
        // Finder-specific rule beyond "the system observes this progress
        // object", so whether Finder draws a spinner or a bar is only
        // provable on a Mac (still open, see task 1670 Notes).
        let progress = Progress(totalUnitCount: -1)
        progress.kind = .file
        progress.setUserInfoObject(Progress.FileOperationKind.downloading, forKey: .fileOperationKindKey)
        progress.isCancellable = true
        progress.isPausable = false
        let cancellation = IPCCancellation()
        progress.cancellationHandler = {
            cancellation.cancel()
        }

        // Task 1670: MUST be the shared App Group container, not
        // `FileManager.default.temporaryDirectory` — see
        // `XPCBridge.hydrateDestinationURL(for:)`'s doc comment for why the
        // old destination could never pass the daemon's containment check.
        // The daemon still decrypts here — round 4 (below) only changes what
        // happens to this copy AFTER decryption, never where it lands.
        let destinationURL: URL
        switch XPCBridge.hydrateDestinationURL(for: itemIdentifier) {
        case .failure(let error):
            completionHandler(nil, nil, error)
            Self.finish(progress)
            return progress
        case .success(let url):
            destinationURL = url
        }

        // Task 1670 round 4 (Codex P1 on PR #75, review thread
        // PRRT_kwDOSLX6Xs6ncqQ7 on `ipc_socket.rs:462`): round 3 handed OUR
        // OWN App-Group staging URL straight to `fetchContents`'s
        // completionHandler and relied on a 2-minute TTL sweep
        // (`crate::ipc_socket::MACOS_HYDRATE_CACHE_TTL`) to eventually delete
        // it. Codex's finding, and it is correct: once `completionHandler` is
        // called, "the File Provider contract transfers control of that
        // local copy to the system; there is no documented maximum delay
        // before the system finishes consuming it" — so deleting that SAME
        // URL on any timer, however generous, can race a busy or suspended
        // `fileproviderd` and reopen this task's ORIGINAL "Couldn't
        // communicate with a helper application" bug.
        //
        // The fix: never hand our own staging URL to the system at all.
        // `copyToSystemTemporaryDirectory(stagedAt:)` below copies the
        // decrypted plaintext into `NSFileProviderManager(for:
        // domain).temporaryDirectoryURL()` — the system-managed, same-volume
        // directory Apple's own docs name specifically for this method (see
        // that function's doc comment for the exact quote) — under a fresh
        // name, and we delete OUR staging copy immediately afterward: we own
        // it, it was NEVER handed to anyone. `completionHandler` below is
        // called with the COPY's URL, never `destinationURL`; from that
        // point its lifetime belongs entirely to the system and this
        // extension never touches it again.
        //
        // The daemon's periodic hydrate-cache TTL sweep (`runner.rs`'s
        // `MACOS_HYDRATE_SWEEP_EVERY_N_TICKS`) and its sign-out/lock/startup
        // purge are UNCHANGED and still run — but with this fix, the ONLY
        // thing they can ever find in this directory is staging orphaned by
        // a crash between the decrypt above and the copy below (this
        // function never runs to completion), not a file the system is
        // relying on. They are now purely a crash backstop, not the primary
        // bound on plaintext lifetime that round 3 made them.
        func cleanupStagedPlaintext() {
            try? FileManager.default.removeItem(at: destinationURL)
        }

        DispatchQueue.global(qos: .userInitiated).async { [self] in
            do {
                try ipc.hydrateFile(
                    itemIdentifier: itemIdentifier,
                    destinationURL: destinationURL,
                    cancellation: cancellation,
                    onProgress: { done, total in
                        // Real progress from the daemon's download + decrypt.
                        // `total` is 0 when the size is unknown: leave the
                        // Progress at its indeterminate -1 rather than show a
                        // wrong bar.
                        if total > 0 {
                            progress.totalUnitCount = total
                            progress.completedUnitCount = min(done, total)
                        }
                    }
                )
                let model = try ipc.item(identifier: itemIdentifier)

                // Copy the decrypted plaintext into the SYSTEM's own handoff
                // directory BEFORE we ever call completionHandler.
                let handoffURL = try copyToSystemTemporaryDirectory(stagedAt: destinationURL)

                // Our staging copy was never handed to the system — only
                // `handoffURL` is, below. Delete it now; there is nothing left
                // to race, because nothing outside this function has ever seen
                // `destinationURL`.
                cleanupStagedPlaintext()

                completionHandler(handoffURL, FileProviderItem(model: model), nil)
                signalErrorResolvedIfPending()
            } catch {
                // Nothing was ever handed to the system on this path —
                // `hydrateFile` failed, the item lookup failed, or the handoff
                // copy itself failed (which, on its own failure, already cleans
                // up any partial copy it made — see its doc comment). Either
                // way `completionHandler` below is called with `nil`, so nothing
                // else will ever clean up our staging copy at `destinationURL`.
                // Do it now; there is no race to lose here.
                cleanupStagedPlaintext()
                if cancellation.isCancelled {
                    // Finder asked for this; report it as a user cancellation
                    // rather than a failure.
                    completionHandler(nil, nil, NSError(domain: NSCocoaErrorDomain, code: NSUserCancelledError, userInfo: nil))
                } else {
                    noteFailure(error)
                    completionHandler(nil, nil, error)
                }
            }
            Self.finish(progress)
        }

        return progress
    }

    /// Mark a fetchContents Progress complete. An indeterminate Progress
    /// (`totalUnitCount == -1`, size never reported) must become a real
    /// 1-of-1 first: `completedUnitCount = totalUnitCount` would set -1 and
    /// leave it indeterminate instead of finished.
    private static func finish(_ progress: Progress) {
        if progress.totalUnitCount < 1 {
            progress.totalUnitCount = 1
        }
        progress.completedUnitCount = progress.totalUnitCount
    }

    /// Task 1670 round 4: copy `sourceURL` (our own App-Group hydrate-cache
    /// staging file, decrypted moments ago) into the SYSTEM-managed directory
    /// `NSFileProviderManager(for: domain).temporaryDirectoryURL()` names
    /// specifically for `fetchContents`, under a fresh unique leaf name, and
    /// return that copy's URL. See `fetchContents`'s doc comment above for
    /// WHY this exists (Codex's P1 on PR #75: never hand our own staging URL
    /// to the system and then delete it on a timer).
    ///
    /// Apple's own docs for `temporaryDirectoryURL()` (developer.apple.com/
    /// documentation/fileprovider/nsfileprovidermanager/temporarydirectoryurl())
    /// — quoted verbatim: "The system guarantees that the temporary URL
    /// refers to a directory on the same volume as the user-visible URL so
    /// that the system can automatically clone or move files between the
    /// temporary URL and the user-visible URL... When you implement your
    /// File Provider extension's `fetchContents(...)` method, the URL you
    /// pass to the completion handler must be on the same volume as the
    /// temporary directory, so the system can clone it to provide the
    /// content for the dataless item." This is the API this class already
    /// holds everything it needs to call: `domain` is the SAME
    /// `NSFileProviderDomain` this extension was initialized with (`init(domain:)`
    /// above) — the one whose enumerator/item calls this whole class already
    /// serves.
    ///
    /// `FileManager.copyItem(at:to:)` is used rather than a raw
    /// `clonefile(2)` call: on APFS — the only filesystem either directory
    /// lives on here, both being under this Mac's boot volume — it is well
    /// known (WWDC "What's New in File Provider", not Apple's public
    /// `copyItem` API reference, which documents no such guarantee) to
    /// perform a copy-on-write clone rather than a byte-for-byte duplicate.
    /// Correctness here never depends on which one actually happens: the
    /// only property this function relies on is that an independent file
    /// exists at `destinationURL` before `fetchContents` removes
    /// `sourceURL`, which `copyItem` guarantees either way.
    ///
    /// On ANY failure — `temporaryDirectoryURL()` throwing, the copy itself
    /// failing, or the permissions fix-up failing — removes whatever partial
    /// copy it may have already created at `destinationURL` before
    /// rethrowing, so a broken or unreadable file never lingers in the
    /// system's own temp directory. Throws a `BeebeebIPCError`, which
    /// already bridges to `NSFileProviderErrorDomain` (see that type's
    /// `CustomNSError` conformance above) — a proper, supported
    /// `NSFileProviderError`, not the ad-hoc unsupported-domain error this
    /// whole task started from.
    ///
    /// **Round 5 (Codex P1 on PR #75, review thread `PRRT_kwDOSLX6Xs6ndhN1`
    /// on `ipc_socket.rs:468`): touches `sourceURL`'s mtime immediately
    /// before the copy, narrowing (not eliminating — see below) a real race
    /// with the daemon's mtime-based TTL sweep.** The daemon's sweep
    /// (`crate::ipc_socket::macos_sweep_stale_hydrate_cache_entries`) has no
    /// cross-process signal for "this file is mid-handoff" — it only ever
    /// looks at mtime. Codex's finding: if this extension is suspended by
    /// the system between `ipc.hydrateFile` finishing and this function
    /// actually running `copyItem`, or if `copyItem` itself takes longer
    /// than the TTL for a very large file, the daemon's sweep can delete
    /// `sourceURL` out from under an in-flight copy, reopening this task's
    /// original bug. Touching the mtime right here means a SLOW `copyItem`
    /// (Codex's second, fully-addressed trigger) gets the FULL TTL as
    /// headroom regardless of file size, and narrows the FIRST trigger
    /// (suspension before this line runs) to the width of ordinary thread
    /// scheduling between `ipc.hydrateFile`/`ipc.item` returning and this
    /// statement — not the width of an entire `copyItem` call. It does NOT
    /// theoretically eliminate an unboundedly long OS suspension landing in
    /// that narrower window; closing that completely would need a
    /// lease/heartbeat protocol between this extension and the daemon
    /// (flagged as a follow-up, out of scope for this patch). `try?`:
    /// best-effort — a failed touch should not block the real copy below.
    private func copyToSystemTemporaryDirectory(stagedAt sourceURL: URL) throws -> URL {
        guard let manager = NSFileProviderManager(for: domain) else {
            throw BeebeebIPCError.daemonUnavailable
        }
        let systemTempDir: URL
        do {
            systemTempDir = try manager.temporaryDirectoryURL()
        } catch {
            throw BeebeebIPCError.invalidResponse(
                "could not resolve the system handoff directory: \(error.localizedDescription)"
            )
        }

        // Reuse `sourceURL`'s leaf name: `XPCBridge.hydrateDestinationURL(for:)`
        // already validated it (`sanitizedHydrateFilename`) and gave it a
        // random per-request suffix, so it is both safe and already unique —
        // no need to derive a second name here. `isDirectory: false`: this
        // MUST be a path to a FILE, not a directory, per `fetchContents`'s
        // completionHandler contract.
        let destinationURL = systemTempDir.appendingPathComponent(sourceURL.lastPathComponent, isDirectory: false)

        // Round 5: see this function's doc comment above — refresh the
        // source's mtime immediately before the copy so the daemon's TTL
        // sweep measures age from "copy about to start", not "originally
        // decrypted", giving a slow copy the full TTL as headroom.
        try? FileManager.default.setAttributes([.modificationDate: Date()], ofItemAtPath: sourceURL.path)

        do {
            try FileManager.default.copyItem(at: sourceURL, to: destinationURL)
        } catch {
            // Round 5 (Codex P2 on PR #75, review thread `PRRT_kwDOSLX6Xs6ndhN-`
            // on this file): `copyItem` can create `destinationURL` and THEN
            // fail partway (ENOSPC, an I/O error mid-copy) — nothing else
            // ever cleans the SYSTEM's temp directory (the daemon's purge/
            // sweep only ever touches the App-Group hydrate-cache dir), so a
            // partial copy left here would linger indefinitely. Remove it,
            // exactly as the permissions-fixup catch below already does.
            try? FileManager.default.removeItem(at: destinationURL)
            throw BeebeebIPCError.invalidResponse("could not stage file for Finder: \(error.localizedDescription)")
        }

        do {
            // Owner-only: this directory is system-managed, not ours, so we
            // cannot assume its default permissions — set them explicitly,
            // same posture as the App-Group staging copy we just deleted.
            try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: destinationURL.path)
        } catch {
            try? FileManager.default.removeItem(at: destinationURL)
            throw BeebeebIPCError.invalidResponse("could not secure staged file for Finder: \(error.localizedDescription)")
        }

        return destinationURL
    }

    // MARK: - 1698 trash routing (ruling: full sync)

    /// Where a user-initiated MOVE (reparent) must land. The trash container
    /// is special: the Finder-side trash IS a reparent to
    /// `.trashContainer`, and it maps to the server's EXISTING trash
    /// operation (`TrashFile` → `DELETE /files/{id}` sets `is_trashed=TRUE`)
    /// — never a metadata move (the server has no trash-container parent).
    static func modifyRoute(newParent: NSFileProviderItemIdentifier) -> ModifyRoute {
        newParent == .trashContainer ? .serverTrash : .metadataUpdate
    }

    enum ModifyRoute: Equatable {
        case metadataUpdate
        case serverTrash
    }

    /// The `deleteItem` disposition. Apple's Replicated contract:
    /// "This is called when the user deletes an item that was already in the
    /// Trash... Unless NSFileProviderDeleteItemRecursive is passed, the
    /// deletion of a directory should be non-recursive. If the deletion
    /// targets a non-empty directory, the extension must reject with
    /// NSFileProviderErrorDirectoryNotEmpty." A child count the daemon did
    /// not send (older daemon) fails OPEN — the ruling's reject rule needs a
    /// count to be provable.
    static func deleteDisposition(
        isFolder: Bool,
        childItemCount: Int64?,
        recursive: Bool
    ) -> DeleteDisposition {
        if isFolder, !recursive, let count = childItemCount, count > 0 {
            return .directoryNotEmpty
        }
        return .queueServerTrash
    }

    enum DeleteDisposition: Equatable {
        case queueServerTrash
        case directoryNotEmpty
    }

    /// What a create or modify the app accepted hands back to the system.
    struct QueuedWriteCompletion {
        let item: NSFileProviderItem?
        let shouldFetchContent: Bool
        let error: Error?
    }

    /// The completion for a create or modify the app answered with
    /// `WriteQueued`. `shouldFetchContent` is false in every branch.
    ///
    /// Apple's contract (`NSFileProviderReplicatedExtension.h`, createItem and
    /// modifyItem): a provider sets `shouldFetchContent` when the content
    /// described by the returned item does NOT match the contents the system
    /// handed over; the system then fetches the provider's content and writes
    /// it to disk. The app uploads exactly the bytes the system handed over,
    /// so there is never anything to fetch. Setting it made the system fetch
    /// the server's previous version and write it over the user's edit, and
    /// after a create fetch an identifier the server never knew (a 404).
    ///
    /// - Queued with an item: the item, as the app describes it.
    /// - Ignored (a name the app never sends), never without an error: a nil item and no
    ///   error means "delete it from disk", a folder with everything in it.
    ///   A create (`creates`) is `excludedFromSync`: the system keeps the file or folder
    ///   on disk, tells us once that it is deleted (an identifier the app does not know,
    ///   which is a success), and creates it again when its metadata changes, so a rename
    ///   to an ordinary name syncs it (NSFileProviderError.h, ExcludedFromSync).
    ///   A modify is never excluded: that same delete would then name the account's item.
    ///   The app takes every name for an item it has; one from another build that answers
    ///   ignored gets the definitive `cannotSynchronize`: the item and its change stay on
    ///   disk, and the system asks again when it changes or the extension is updated.
    /// - Queued but no item (an app from another build, or the app could not
    ///   read the row back): the transient `serverUnreachable` error, never a
    ///   nil item. For a modify, Apple treats a nil item as "delete the item on
    ///   disk" (REPL.h:629-634); with the error the system keeps the file and
    ///   retries (REPL.h:731-736). Spec 2026-10-09 §7.3.
    static func queuedWriteCompletion(_ result: WriteQueueResult, creates: Bool = false) -> QueuedWriteCompletion {
        if result.ignored {
            let error: Error = creates
                ? NSFileProviderError(.excludedFromSync)
                : BeebeebIPCError.daemonRejected("Beebeeb does not sync a name like this. Your change is still on this Mac.")
            return QueuedWriteCompletion(item: nil, shouldFetchContent: false, error: error)
        }
        if let model = result.item {
            return QueuedWriteCompletion(item: FileProviderItem(model: model), shouldFetchContent: false, error: nil)
        }
        // A nil item would make the system delete the item on disk (REPL.h:629-634).
        return QueuedWriteCompletion(
            item: nil,
            shouldFetchContent: false,
            error: BeebeebIPCError.invalidResponse("the app queued the write but returned no item")
        )
    }

    /// Whether the system knew the item as one in the Trash when it asked for its delete: the metadata version it hands
    /// back ends in the status (`ipc_socket/payloads.rs`), before the marks for keeping, moving and trashing. Finder also
    /// calls `deleteItem` for a live item, which goes to the Trash first, as one the account has. A repeated call after a
    /// lost answer still names the live version.
    static func wasInTrash(_ version: NSFileProviderItemVersion) -> Bool {
        var known = (String(data: version.metadataVersion, encoding: .utf8) ?? "").split(separator: ":").map(String.init)
        while let last = known.last, ["movable", "kept", "trashable", "whole"].contains(last) {
            known.removeLast()
        }
        return known.last == "trashing"
    }

    /// The server trash / permanent-delete path for one item. The DAEMON
    /// decides the outcome: an unknown item is an idempotent `Ignored`
    /// (ruling: "unknown items report success"), a known item queues the
    /// `TrashFile` op (for an in-trash item the server-side re-trash is an
    /// idempotent no-op — see the task's deviation on delete-forever).
    private func queueServerTrash(
        identifier: NSFileProviderItemIdentifier,
        baseVersion: NSFileProviderItemVersion,
        forGood: Bool,
        completionHandler: @escaping (Error?) -> Void
    ) {
        do {
            _ = try ipc.queueDeleteItem(
                itemIdentifier: identifier,
                baseVersionIdentifier: Self.versionIdentifier(baseVersion),
                forGood: forGood
            )
            completionHandler(nil)
            signalErrorResolvedIfPending()
        } catch {
            noteFailure(error)
            completionHandler(error)
        }
    }

    // dm-54 `existingItem` and dm-89 `resolveMayAlreadyExist` live in MayAlreadyExist.swift (size ratchet).

    /// mac-258: fresh creates and modifies are answered here, off the File Provider callback
    /// thread (as `deleteItem` already was), so one slow answer never holds the next call. At most
    /// six at once: a large Finder copy must not open hundreds of exchanges with the app.
    private static let writeQueue: OperationQueue = {
        let queue = OperationQueue()
        queue.name = "io.beebeeb.fileprovider.writes"
        queue.maxConcurrentOperationCount = 6
        queue.qualityOfService = .userInitiated
        return queue
    }()

    /// mac-258: `.mayAlreadyExist` replays are answered here, at most four at once. A reimport
    /// replays thousands; on their own queue they never hold a fresh Finder create (mac-255: 0 of
    /// them reached the app in 5.5 h behind 8,769 replays answered one by one).
    private static let replayQueue: OperationQueue = {
        let queue = OperationQueue()
        queue.name = "io.beebeeb.fileprovider.replays"
        queue.maxConcurrentOperationCount = 4
        queue.qualityOfService = .utility
        return queue
    }()

    private static func elapsedMs(since start: DispatchTime) -> Int {
        Int((DispatchTime.now().uptimeNanoseconds &- start.uptimeNanoseconds) / 1_000_000)
    }

    func createItem(
        basedOn itemTemplate: NSFileProviderItem,
        fields: NSFileProviderItemFields,
        contents url: URL?,
        options: NSFileProviderCreateItemOptions = [],
        request: NSFileProviderRequest,
        completionHandler: @escaping (NSFileProviderItem?, NSFileProviderItemFields, Bool, Error?) -> Void
    ) -> Progress {
        if options.rawValue != 0 {
            // Spec §8.8 (m-16): recorded for D9; the write is handled as usual.
            ExtensionLog.writeOptions(
                call: .create, options: UInt(options.rawValue), item: itemTemplate.itemIdentifier.rawValue
            )
        }
        let contentType = itemTemplate.contentType
        let kind: BeebeebItemKind = contentType?.conforms(to: .folder) == true ? .folder : .file
        ExtensionLog.createBegin(options: UInt(options.rawValue), kind: kind)
        let started = DispatchTime.now()
        let progress = Progress(totalUnitCount: 1)
        let queue = options.contains(.mayAlreadyExist) ? Self.replayQueue : Self.writeQueue
        queue.addOperation { [self] in
            let (completion, outcome) = answerCreate(
                itemTemplate, contents: url, options: options, kind: kind, contentType: contentType
            )
            completionHandler(completion.item, [], completion.shouldFetchContent, completion.error)
            // An ignored create carries an error for the system, but the app did answer.
            if let error = completion.error, outcome != .ignored {
                // Transient: noted like every other, so the next success lifts the throttle.
                noteFailure(error)
            } else {
                signalErrorResolvedIfPending()
            }
            ExtensionLog.createAnswered(ms: Self.elapsedMs(since: started), outcome: outcome, error: completion.error)
            progress.completedUnitCount = 1
        }
        return progress
    }

    /// The work of `createItem`, run on `writeQueue` or `replayQueue`: what the create completes
    /// with, and how it was answered for the log.
    private func answerCreate(
        _ itemTemplate: NSFileProviderItem,
        contents url: URL?,
        options: NSFileProviderCreateItemOptions,
        kind: BeebeebItemKind,
        contentType: UTType?
    ) -> (QueuedWriteCompletion, ExtensionLog.CreateOutcome) {
        do {
            // Task 1698: the trash container is a SYSTEM container — creating
            // inside it is not a server operation (an "undelete" would be a
            // reparent back OUT, never a create). Refuse honestly.
            // PR #100 review (Codex P2): a deliberate policy refusal —
            // definitive (daemonRejected), not a transient unavailability.
            if itemTemplate.parentItemIdentifier == .trashContainer {
                throw BeebeebIPCError.daemonRejected(
                    "Beebeeb cannot create items inside the Trash."
                )
            }
            // Spec 2026-10-09 §7.2: the system recreates an item it could not delete because
            // the person edited it. The template's identifier is the item the delete was for,
            // and its content version is the base of the edit (REPL.h:462-470).
            let deletionConflicted = options.contains(.deletionConflicted)
            // dm-54/dm-89: a reimport or re-enumeration replays creates for items the server already
            // has. A folder, or a file with the server's bytes, is the server's item; a file that
            // differs is uploaded as a new version of it, never dropped. mac-258: the daemon is
            // asked for that one child, not the parent's whole list.
            if options.contains(.mayAlreadyExist),
               let replayed = try Self.resolveMayAlreadyExist(
                   parent: itemTemplate.parentItemIdentifier, filename: itemTemplate.filename, kind: kind, contents: url,
                   find: { try self.ipc.findChild(parent: $0, filename: $1, kind: $2) },
                   queueNewVersion: { existing in
                       try self.ipc.queueModifyItem(
                           itemIdentifier: NSFileProviderItemIdentifier(existing.identifier),
                           parentIdentifier: itemTemplate.parentItemIdentifier, filename: existing.filename, kind: .file,
                           contentsURL: url, contentType: contentType?.identifier,
                           baseVersionIdentifier: existing.contentVersion ?? existing.versionIdentifier,
                           changedFields: .contents
                       )
                   }
               ) {
                return (replayed.completion, replayed.action == .uploadNewVersion ? .newVersion : .existing)
            }
            let result = try ipc.queueCreateItem(
                parentIdentifier: itemTemplate.parentItemIdentifier,
                filename: itemTemplate.filename,
                kind: kind,
                contentsURL: url,
                contentType: kind == .file ? contentType?.identifier : nil,
                deletionConflicted: deletionConflicted,
                templateIdentifier: deletionConflicted ? itemTemplate.itemIdentifier.rawValue : nil,
                templateContentVersion: deletionConflicted ? itemTemplate.itemVersion.flatMap { Self.versionIdentifier($0) } : nil
            )
            return (Self.queuedWriteCompletion(result, creates: true), result.ignored ? .ignored : .queued)
        } catch {
            return (QueuedWriteCompletion(item: nil, shouldFetchContent: false, error: error), .error)
        }
    }

    // `modifyStillPendingFields` lives in ModifyFields.swift (LD-0113: this file's size ratchet).

    func modifyItem(
        _ item: NSFileProviderItem,
        baseVersion version: NSFileProviderItemVersion,
        changedFields: NSFileProviderItemFields,
        contents newContents: URL?,
        options: NSFileProviderModifyItemOptions = [],
        request: NSFileProviderRequest,
        completionHandler: @escaping (NSFileProviderItem?, NSFileProviderItemFields, Bool, Error?) -> Void
    ) -> Progress {
        if options.rawValue != 0 {
            // Spec §8.8 (m-16): recorded for D9; the write is handled as usual.
            ExtensionLog.writeOptions(
                call: .modify, options: UInt(options.rawValue), item: item.itemIdentifier.rawValue
            )
        }
        let progress = Progress(totalUnitCount: 1)
        // mac-258: off the callback thread, as `createItem`; a merge's replayed modifies on the replay queue.
        let queue = options.contains(.mayAlreadyExist) ? Self.replayQueue : Self.writeQueue
        queue.addOperation { [self] in
            answerModify(item, baseVersion: version, changedFields: changedFields, contents: newContents, completionHandler: completionHandler)
            progress.completedUnitCount = 1
        }
        return progress
    }

    /// The work of `modifyItem`, run on `writeQueue` or `replayQueue`.
    private func answerModify(
        _ item: NSFileProviderItem,
        baseVersion version: NSFileProviderItemVersion,
        changedFields: NSFileProviderItemFields,
        contents newContents: URL?,
        completionHandler: @escaping (NSFileProviderItem?, NSFileProviderItemFields, Bool, Error?) -> Void
    ) {
        // LD-0113 §6.3, Amendment 7: a rename, move, trash or content edit of a protected item is refused here too.
        if let refusal = BeebeebProviderItem.protectedRefusal(
            changedFields: changedFields, newParent: item.parentItemIdentifier, model: { try? ipc.item(identifier: item.itemIdentifier) }
        ) {
            completionHandler(nil, [], false, refusal)
            return
        }
        do {
            // Task 1698 (trash ruling): a reparent INTO the trash container
            // is the Finder-side TRASH — map it to the server's existing
            // trash operation. The daemon parks the row `Trashing`, so the
            // change feed immediately presents the item under the trash
            // container (matching what the system just did in its own
            // replica), and the queued op converges the server side.
            if Self.modifyRoute(newParent: item.parentItemIdentifier) == .serverTrash
                && changedFields.rawValue & NSFileProviderItemFields.parentItemIdentifier.rawValue != 0
            {
                let trashBase = try Self.saveBeforeTrash(
                    changedFields: changedFields, contents: newContents, version: version,
                    lookup: { try ipc.item(identifier: item.itemIdentifier) },
                    save: { now, contents in
                        try ipc.queueModifyItem(
                            itemIdentifier: item.itemIdentifier,
                            parentIdentifier: NSFileProviderItemIdentifier(now.parentIdentifier),
                            filename: now.filename, kind: .file, contentsURL: contents,
                            contentType: item.contentType?.identifier,
                            baseVersionIdentifier: Self.versionIdentifier(version), changedFields: .contents
                        ).item
                    }
                )
                queueServerTrash(
                    identifier: item.itemIdentifier,
                    baseVersion: trashBase,
                    forGood: false
                ) { error in
                    let answer = Self.answerAfterTrash(error) { try self.ipc.item(identifier: item.itemIdentifier) }
                    completionHandler(answer.item, [], false, answer.error)
                }
                return
            }
            let contentType = item.contentType
            let kind: BeebeebItemKind = contentType?.conforms(to: .folder) == true ? .folder : .file
            let result = try ipc.queueModifyItem(
                itemIdentifier: item.itemIdentifier,
                parentIdentifier: item.parentItemIdentifier,
                filename: item.filename,
                kind: kind,
                contentsURL: newContents,
                contentType: kind == .file ? contentType?.identifier : nil,
                baseVersionIdentifier: Self.versionIdentifier(version),
                changedFields: changedFields
            )
            let completion = Self.queuedWriteCompletion(result)
            let stillPending = Self.modifyStillPendingFields(
                changedFields: changedFields,
                hasContents: newContents != nil,
                template: item,
                returned: completion.item
            )
            completionHandler(completion.item, stillPending, completion.shouldFetchContent, completion.error)
            if let error = completion.error {
                // Transient: noted like every other, so the next success lifts the throttle.
                noteFailure(error)
            } else {
                signalErrorResolvedIfPending()
            }
        } catch {
            noteFailure(error)
            completionHandler(nil, [], false, error)
        }
    }

    /// Async variant of the server-trash queue for the modifyItem path (the
    /// work runs off the callback queue; the Progress completes immediately).
    func deleteItem(
        identifier: NSFileProviderItemIdentifier,
        baseVersion version: NSFileProviderItemVersion,
        options: NSFileProviderDeleteItemOptions = [],
        request: NSFileProviderRequest,
        completionHandler: @escaping (Error?) -> Void
    ) -> Progress {
        let progress = Progress(totalUnitCount: 1)
        DispatchQueue.global(qos: .userInitiated).async { [self] in
            // Apple's contract: deleteItem fires for items ALREADY in the
            // Trash ("delete forever"). The lookup only feeds the
            // directoryNotEmpty proof; every actual outcome is the daemon's
            // call: an unknown item is an idempotent `Ignored` (ruling:
            // success), a known item queues the server trash op (an
            // in-trash item's re-trash is an idempotent server no-op — the
            // "delete forever" gap is recorded as task 1698's deviation 2).
            let model = try? ipc.item(identifier: identifier)
            // LD-0113 §6.3: a protected item is refused here too, not only by its capabilities.
            if let refusal = BeebeebProviderItem.protectedRefusal(model: { model }) {
                completionHandler(refusal)
                progress.completedUnitCount = 1
                return
            }
            let isFolder = model?.kind == .folder
            let childItemCount = model?.childItemCount
            guard Self.deleteDisposition(
                isFolder: isFolder,
                childItemCount: childItemCount,
                recursive: options.contains(.recursive)
            ) != .directoryNotEmpty else {
                completionHandler(NSError(
                    domain: NSFileProviderErrorDomain,
                    code: NSFileProviderError.directoryNotEmpty.rawValue,
                    userInfo: [NSLocalizedDescriptionKey: "This folder still has items inside. Delete them first, or empty the Trash."]
                ))
                progress.completedUnitCount = 1
                return
            }
            queueServerTrash(
                identifier: identifier,
                baseVersion: version,
                forGood: Self.wasInTrash(version),
                completionHandler: completionHandler
            )
            progress.completedUnitCount = 1
        }
        return progress
    }

    func invalidate() {
        _ = domain
    }

    private static func versionIdentifier(_ version: NSFileProviderItemVersion) -> String? {
        String(data: version.contentVersion, encoding: .utf8)
    }
}

final class FileProviderEnumerator: NSObject, NSFileProviderEnumerator {
    private let containerIdentifier: NSFileProviderItemIdentifier
    private let ipc: XPCBridge
    private let domain: NSFileProviderDomain

    init(containerIdentifier: NSFileProviderItemIdentifier, ipc: XPCBridge, domain: NSFileProviderDomain) {
        self.containerIdentifier = containerIdentifier
        self.ipc = ipc
        self.domain = domain
        super.init()
    }

    func invalidate() {}

    /// The change observer's suggested batch size, defaulting when the system
    /// declines to suggest (it is an optional protocol property, imported as
    /// `Int?`). Apple caps the system at 100× the suggestion; our default of
    /// 100 matches the daemon's page ceiling.
    private static func batchSize(_ observer: NSFileProviderChangeObserver) -> Int {
        let suggested = observer.suggestedBatchSize ?? 0
        return suggested > 0 ? min(suggested, 10_000) : 100
    }

    /// The enumeration observer's suggested page size, same optional-property
    /// handling.
    private static func pageSize(_ observer: NSFileProviderEnumerationObserver) -> Int {
        let suggested = observer.suggestedPageSize ?? 0
        return suggested > 0 ? min(suggested, 10_000) : 100
    }

    // MARK: enumerateItems — paged, stable ordering

    /// Task 1697: paged enumeration. The daemon returns the container's full
    /// listing; we slice it into pages of the SYSTEM-SUGGESTED size, sorted
    /// by name (stable across pages: the sort happens over the WHOLE list
    /// before slicing, so a page never reshuffles), and hand the system a
    /// ≤500-byte resume token naming the next offset. Apple caps page data
    /// at 500 bytes — a decimal offset trivially fits.
    func enumerateItems(
        for observer: NSFileProviderEnumerationObserver,
        startingAt page: NSFileProviderPage
    ) {
        DispatchQueue.global(qos: .userInitiated).async { [self] in
            do {
                let models = try Self.listModels(
                    containerIdentifier: containerIdentifier,
                    ipc: ipc
                )
                ExcludedNames.offerAgain(in: domain)
                // Stable ordering: sort the FULL list once. Slicing a sorted
                // list keeps every page's ordering stable across re-paging.
                let sorted = models.sorted { lhs, rhs in
                    if lhs.filename.caseInsensitiveCompare(rhs.filename) != .orderedSame {
                        return lhs.filename.caseInsensitiveCompare(rhs.filename) == .orderedAscending
                    }
                    return lhs.identifier < rhs.identifier
                }
                let start = Self.pageOffset(page)
                let pageSize = Self.pageSize(observer)
                let end = min(start + pageSize, sorted.count)
                guard start < sorted.count else {
                    observer.finishEnumerating(upTo: nil)
                    return
                }
                observer.didEnumerate(sorted[start..<end].map(FileProviderItem.init(model:)))
                if end < sorted.count {
                    let nextPage = Data(Self.resumeTokenPrefix.utf8) + Data(String(end).utf8)
                    observer.finishEnumerating(upTo: NSFileProviderPage(nextPage))
                } else {
                    observer.finishEnumerating(upTo: nil)
                }
            } catch BeebeebIPCError.daemonUnavailable {
                // dm-41/dm-54: an unreachable daemon is NOT an empty container, at the root or below it.
                // Report a retryable error so the system asks again when the daemon is back.
                observer.finishEnumeratingWithError(Self.rootListingError())
            } catch {
                observer.finishEnumeratingWithError(error)
            }
        }
    }

    /// dm-41: an unreachable daemon at the root is a retryable error, never an empty success.
    static func rootListingError() -> Error {
        NSFileProviderError(.serverUnreachable)
    }

    /// dm-41: the daemon answers "sync anchor expired" for an anchor from another database (0.8.x replica, fresh
    /// state.db). The system must list again, and the stale materialized filter and anchor must not survive it.
    static func isAnchorExpired(_ error: Error) -> Bool {
        if case BeebeebIPCError.daemonRejected(let message) = error {
            // dm-54: the engine prefixes every ListChanges failure with "sync anchor expired", but only the
            // state db's real expiry carries the "(expired)" marker; a transient database error must not
            // force a full re-list.
            let lower = message.lowercased()
            return lower.contains("sync anchor expired") && lower.contains("(expired)")
        }
        return false
    }

    static func changesError(_ error: Error, stateURL: URL? = WorkingSetStore.stateURL()) -> Error {
        guard isAnchorExpired(error) else {
            // dm-54: any other failure is retryable (the system asks again), never a forced re-list.
            if case BeebeebIPCError.daemonRejected = error {
                return NSFileProviderError(.serverUnreachable)
            }
            return error
        }
        if let stateURL {
            WorkingSetStore.reset(at: stateURL)
        }
        return NSFileProviderError(.syncAnchorExpired)
    }

    private static let resumeTokenPrefix = "beebeeb-page:"

    /// Decode a resume token. System-provided initial pages
    /// (`InitialPageSortedByName`/`...ByDate`/empty) decode to offset 0; a
    /// token we minted decodes to its offset; anything else (corrupt) also
    /// restarts at 0 — restarting can only re-deliver already-seen items,
    /// which is idempotent for the system, while failing the enumeration
    /// would leave the folder permanently blank.
    static func pageOffset(_ page: NSFileProviderPage) -> Int {
        let text = String(decoding: Data(page as NSData), as: UTF8.self)
        guard text.hasPrefix(resumeTokenPrefix), let offset = Int(text.dropFirst(resumeTokenPrefix.count)) else {
            return 0
        }
        return max(0, offset)
    }

    /// Full listing for a container. The daemon routes containers inside
    /// `list_file_provider_items` (root = the real top-level tree; real
    /// folders = children by the contract's parent).
    private static func listModels(
        containerIdentifier: NSFileProviderItemIdentifier,
        ipc: XPCBridge
    ) throws -> [BeebeebProviderItem] {
        try ipc.enumerate(containerIdentifier: containerIdentifier)
    }

    // MARK: enumerateChanges — the working-set machinery (task 1697)

    /// Task 1697 — the core gap. Pull the daemon's change log since the
    /// system's anchor, report updates/deletes, and finish with the REAL
    /// anchor. Apple (`Enum.h:170-202`): these are "really required. System
    /// performance will be severely degraded if they are not implemented."
    /// One page of the log per call (`nextBatch`), with that page's own anchor:
    /// the system refuses a batch far over its suggested size, and one that is
    /// interrupted goes on from the last page it took.
    func enumerateChanges(
        for observer: NSFileProviderChangeObserver,
        from syncAnchor: NSFileProviderSyncAnchor
    ) {
        DispatchQueue.global(qos: .userInitiated).async { [self] in
            do {
                // An unparseable anchor means the log no longer contains that
                // cursor: the system must drop its caches and rescan
                // (Apple's documented expiry handling), never continue.
                guard let since = WorkingSetStore.decodeAnchor(Data(syncAnchor as NSData)) else {
                    throw NSError(
                        domain: NSFileProviderErrorDomain,
                        code: NSFileProviderError.syncAnchorExpired.rawValue,
                        userInfo: [NSLocalizedDescriptionKey: "The sync anchor is no longer valid; starting over."]
                    )
                }

                let materialized: Set<String>? = Self.materializedContainersForFiltering()
                let limit = Self.batchSize(observer)
                let batch = try Self.nextBatch(
                    after: since == 0 ? nil : String(since),
                    belongs: { change in
                        Self.changeBelongsToContainer(change, container: containerIdentifier, materialized: materialized)
                    },
                    page: { cursor in try ipc.listChanges(sinceAnchor: cursor, limit: limit) }
                )
                ExcludedNames.offerAgain(in: domain)
                if !batch.updates.isEmpty {
                    observer.didUpdate(batch.updates)
                }
                if !batch.deletions.isEmpty {
                    observer.didDeleteItems(withIdentifiers: batch.deletions)
                }

                if let anchor = batch.anchor {
                    // Task 1697 review fix: the daemon's anchor is a raw
                    // decimal rowid; the system's wire anchor must be the
                    // encoded `v1:` form. A raw decimal handed to the system
                    // comes back through `enumerateChanges(from:)`, fails
                    // `decodeAnchor`, and answers `syncAnchorExpired` — a
                    // full rescan after EVERY batch.
                    if let wire = WorkingSetStore.encodeDaemonAnchor(anchor) {
                        WorkingSetStore.recordAnchor(wire)
                        observer.finishEnumeratingChanges(
                            upTo: NSFileProviderSyncAnchor(Data(wire.utf8)),
                            moreComing: batch.moreComing
                        )
                    } else {
                        // Unparseable daemon anchor: do not advance the
                        // system's cursor past what we can decode. Report
                        // up-to-date from the starting anchor — the next
                        // enumeration re-derives from it safely.
                        observer.finishEnumeratingChanges(
                            upTo: NSFileProviderSyncAnchor(Data(syncAnchor as NSData)),
                            moreComing: false
                        )
                    }
                } else {
                    // An empty log has no anchor yet: finish with the starting
                    // anchor so the system's cursor does not regress, and
                    // report up-to-date.
                    observer.finishEnumeratingChanges(
                        upTo: NSFileProviderSyncAnchor(Data(syncAnchor as NSData)),
                        moreComing: false
                    )
                }
            } catch {
                observer.finishEnumeratingWithError(Self.changesError(error))
            }
        }
    }

    /// What one call reports: a page's changes for this container, the
    /// daemon's anchor after it (nil: the log is empty), and whether the
    /// system must ask again.
    struct ChangeBatch {
        var updates: [FileProviderItem] = []
        var deletions: [NSFileProviderItemIdentifier] = []
        var anchor: String?
        var moreComing = false
    }

    /// The first page after `cursor` that has something for this container.
    /// Pages with nothing for it are passed over. `page` reads one page of the
    /// daemon's log; the log is at its end when the anchor stops advancing.
    static func nextBatch(
        after cursor: String?,
        belongs: (XPCBridge.DaemonChange) -> Bool,
        page: (String?) throws -> XPCBridge.ChangesPage
    ) rethrows -> ChangeBatch {
        var batch = ChangeBatch(anchor: cursor)
        while true {
            let response = try page(batch.anchor)
            for change in response.changes where belongs(change) {
                if change.kind == "deleted" {
                    batch.deletions.append(NSFileProviderItemIdentifier(change.fileID))
                } else if let item = change.item {
                    // Every other kind carries the full item payload; a row
                    // that vanished between the change and this poll has
                    // none: skip it (its later `deleted` row, if any,
                    // reports the exit).
                    batch.updates.append(FileProviderItem(model: item))
                }
            }
            guard let anchor = response.nextAnchor, anchor != batch.anchor else {
                return batch
            }
            batch.anchor = anchor
            if !batch.updates.isEmpty || !batch.deletions.isEmpty {
                batch.moreComing = true
                return batch
            }
        }
    }

    /// The persisted materialized set, or nil when it has never been
    /// populated (fail-open: Apple's documented "working set is the entire
    /// dataset" fallback — report everything until the first
    /// materialization event arrives).
    private static func materializedContainersForFiltering() -> Set<String>? {
        let state = WorkingSetStore.loadState()
        return state.materializedContainers.isEmpty ? nil : state.materializedContainers
    }

    /// Filtering rules per container:
    /// - `.workingSet` (the ONLY container Replicated honors): Apple's
    ///   materialized-set filter — report when old-or-new parent is
    ///   materialized (the root container always is; task 1701 removed the
    ///   synthetic namespace roots that used to be always-materialized too).
    ///   A kept item always passes: the system must hear that it is kept to
    ///   download it, also in a folder nobody opened in Finder yet. So does a
    ///   change of what is kept (`kept`): the system must hear of the release
    ///   too, or it keeps the item for good.
    /// - Any other container: only items whose old-or-new parent IS that
    ///   container (the system also drives per-container change
    ///   enumerations; delivering unrelated items would confuse it).
    static func changeBelongsToContainer(
        _ change: XPCBridge.DaemonChange,
        container: NSFileProviderItemIdentifier,
        materialized: Set<String>?
    ) -> Bool {
        if container == .workingSet {
            if change.kind == "kept" || change.item?.pinned == true {
                return true
            }
            return WorkingSetStore.changeTouchesMaterialized(
                oldParent: change.oldParentID,
                newParent: change.newParentID ?? change.item?.parentIdentifier,
                materialized: materialized
            )
        }
        let containerID = container.rawValue
        if change.newParentID == containerID || change.item?.parentIdentifier == containerID {
            return true
        }
        // A reparent OUT of this container must also be reported so the
        // container's view drops the item.
        return change.oldParentID == containerID
    }

    func currentSyncAnchor(completionHandler: @escaping (NSFileProviderSyncAnchor?) -> Void) {
        DispatchQueue.global(qos: .userInitiated).async { [self] in
            // Daemon-sourced first (its persistent cursor is the truth); the
            // App Group copy is the crash-recovery fallback when the daemon
            // is unreachable — this call must never block on a dead daemon
            // for long (sendRequest times out at metadataTimeoutSeconds).
            var anchor: String?
            if let daemonAnchor = try? ipc.syncAnchor() {
                ExcludedNames.offerAgain(in: domain)
                // Task 1697 review fix: encode the daemon's raw decimal rowid
                // into the wire form BEFORE handing it to the system or
                // persisting it — a raw decimal fails decodeAnchor on the
                // next enumerateChanges (syncAnchorExpired → full rescan).
                anchor = WorkingSetStore.encodeDaemonAnchor(daemonAnchor)
                if let anchor {
                    WorkingSetStore.recordAnchor(anchor)
                }
            }
            if anchor == nil {
                anchor = WorkingSetStore.loadState().lastAnchor
            }
            if let anchor {
                completionHandler(NSFileProviderSyncAnchor(Data(anchor.utf8)))
            } else {
                completionHandler(nil)
            }
        }
    }
}

/// Task 1697: `materializedItemsDidChange` — the system tells this extension
/// that the set of materialized items changed. Per Apple's Replicated
/// contract we (a) record the materialized DIRECTORIES in the App Group store
/// so the working-set filter survives process death, (b) publish the set to
/// the daemon (`ReportMaterialized`) so ITS signal filtering can use it, and
/// (c) signal the working set ourselves so pending changes for the newly
/// materialized subtree are delivered promptly.
///
/// The heavy work runs off the callback; the completion handler fires when
/// the bookkeeping is done (Apple budgets "a few seconds").
extension FileProviderExtension {
    func materializedItemsDidChange(completionHandler: @escaping () -> Void) {
        DispatchQueue.global(qos: .utility).async { [self] in
            defer { completionHandler() }
            guard let manager = NSFileProviderManager(for: domain) else {
                return
            }
            // The roles are REVERSED on this enumerator (Apple,
            // NSFileProviderManager.h): WE call enumerateItems on the system's
            // materialized-set enumerator and observe what it reports. Start
            // from `NSData()` per the header (the sort-page constants do not
            // apply).
            let collector = MaterializedSetCollector()
            let enumerator = manager.enumeratorForMaterializedItems()
            var page: NSFileProviderPage = NSFileProviderPage(Data())
            var safetyPages = 0
            while safetyPages < 100 {
                safetyPages += 1
                // Task 1697 review fix: page completion is signalled by the
                // COLLECTOR when the system's finish callback lands — NOT
                // when `enumerateItems(for:startingAt:)` returns. Delivery
                // happens via didEnumerate/finishEnumerating ASYNCHRONOUSLY;
                // waiting on the method's return woke this loop early,
                // `collector.nextPage` was still nil, the loop broke, and an
                // EMPTY materialized set was persisted (filtering never
                // became effective).
                collector.beginPage()
                let pageToSend = page
                DispatchQueue.global(qos: .utility).async {
                    enumerator.enumerateItems(for: collector, startingAt: pageToSend)
                }
                // Bounded wait: a silent/hung enumerator must not block the
                // completion handler forever (Apple budgets "a few seconds"
                // for this callback). A timeout breaks pagination instead of
                // racing a still-in-flight page with the next request.
                if collector.waitPageCompletion(timeout: .seconds(5)) == .timedOut {
                    break
                }
                guard let next = collector.nextPage, !collector.finished else {
                    break
                }
                page = next
            }
            // The materialized set enumerates ITEMS (files and folders);
            // the filter needs the DIRECTORIES (containers).
            let directories = collector.collectedFolderIdentifiers()
            var state = WorkingSetStore.loadState()
            let changed = state.materializedContainers != directories
            state.materializedContainers = directories
            WorkingSetStore.persist(state)
            ipc.reportMaterializedContainers(Array(directories))
            if changed {
                // New materialized containers may have pending changes that
                // were filtered out before; nudge the system to re-consult
                // the working set. Best-effort.
                manager.signalEnumerator(for: .workingSet) { _ in }
            }
        }
    }
}

// Task 1699: `pendingItemsDidChange` (macOS 11.3+, V3_1). The DIRECTION is
// system → extension: the system calls this when ITS set of pending items
// (uploads/downloads in flight) has refreshed — it tracks the pending set
// itself (`NSFileProviderManager.enumeratorForPendingItems`) and needs no
// computation from us to know when it changed. An implementation may use the
// moment to, say, notify a companion app via its own IPC; today there is no
// consumer for that, so the honest implementation logs and completes
// immediately — Apple budgets only "a few seconds" for the callback, and a
// slow or hung one stalls the system's pending-set bookkeeping.
extension FileProviderExtension {
    func pendingItemsDidChange(completionHandler: @escaping () -> Void) {
        ExtensionLog.pendingItemsDidChange()
        completionHandler()
    }
}

// Task 1699: `NSFileProviderThumbnailing`. The server has generated encrypted
// thumbnails for images/videos since task 1692 (three fixed-size variants:
// small/medium/large). The daemon fetches + decrypts one variant and stages
// the plaintext (FetchThumbnail IPC, mirroring hydrate's staging handoff);
// this extension reads it back, deletes the staging copy and hands the Data
// to the system. Thumbnail cache invalidation rides `itemVersion
// .contentVersion` (a changed contentVersion forces a re-download AND
// invalidates the thumbnail cache — no extra plumbing needed here, and the
// contentVersion format is deliberately NOT touched by this task).
extension FileProviderExtension: NSFileProviderThumbnailing {
    func fetchThumbnails(
        for itemIdentifiers: [NSFileProviderItemIdentifier],
        requestedSize: CGSize,
        perThumbnailCompletionHandler: @escaping (NSFileProviderItemIdentifier, Data?, Error?) -> Void,
        completionHandler: @escaping (Error?) -> Void
    ) -> Progress {
        let progress = Progress(totalUnitCount: Int64(max(itemIdentifiers.count, 1)))
        DispatchQueue.global(qos: .utility).async { [self] in
            let maxDimension = Self.thumbnailMaxDimension(requestedSize: requestedSize)
            for identifier in itemIdentifiers {
                if progress.isCancelled {
                    break
                }
                do {
                    let model = try ipc.item(identifier: identifier)
                    if Self.thumbnailEligible(kind: model.kind, contentType: model.contentType) {
                        switch XPCBridge.hydrateDestinationURL(for: identifier) {
                        case .failure(let error):
                            perThumbnailCompletionHandler(identifier, nil, error)
                        case .success(let stagingURL):
                            do {
                                _ = try ipc.fetchThumbnail(
                                    itemIdentifier: identifier,
                                    destinationURL: stagingURL,
                                    maxDimension: maxDimension
                                )
                                let data = try Data(contentsOf: stagingURL)
                                // The staging copy is ours alone (never handed
                                // to the system — same ownership rule as
                                // fetchContents' round-4 fix); delete it now.
                                try? FileManager.default.removeItem(at: stagingURL)
                                perThumbnailCompletionHandler(identifier, data, nil)
                            } catch {
                                try? FileManager.default.removeItem(at: stagingURL)
                                perThumbnailCompletionHandler(identifier, nil, error)
                            }
                        }
                    } else {
                        // Honestly "no thumbnail": folders and non-image/video
                        // content types have none to give. Not an error.
                        perThumbnailCompletionHandler(identifier, nil, nil)
                    }
                } catch {
                    perThumbnailCompletionHandler(identifier, nil, error)
                }
                progress.completedUnitCount += 1
            }
            if progress.isCancelled {
                completionHandler(CocoaError(.userCancelled))
            } else {
                completionHandler(nil)
            }
        }
        return progress
    }

    // MARK: - Thumbnail decision helpers (pure, harness-tested)

    /// The pixel budget for a requested point size. Finder sizes are in
    /// points; the server's variants are fixed pixel sizes, so a budget in
    /// PIXELS is what the bucket picker needs. Assumption (documented):
    /// 2x (Retina) — Finder on this Mac's target hardware asks for retina
    /// imagery; a 1x display only makes us fetch a slightly larger variant
    /// than strictly needed, never a worse image. The LARGER side governs
    /// (icons are square-ish; a thumbnail is square-cropped server-side).
    /// Clamped to 1024 (the server's largest variant is a few hundred
    /// pixels — a bigger budget only risks decode memory) and defaulted to
    /// 256 for zero/non-finite requests (never 0).
    static func thumbnailMaxDimension(requestedSize: CGSize, scale: CGFloat = 2) -> UInt32 {
        let points = max(requestedSize.width, requestedSize.height)
        guard points.isFinite, points > 0 else {
            return 256
        }
        return UInt32(min((points * scale).rounded(.up), 1024))
    }

    /// Which encrypted variant to fetch. Buckets mirror the daemon's
    /// `thumbnail_variant` (ipc_socket.rs), which mirrors the Windows
    /// provider (windows_cf/thumbnail_provider.rs): ≤96 "small", ≤256
    /// "medium", else "large".
    static func thumbnailVariant(maxDimension: UInt32) -> String {
        if maxDimension <= 96 {
            return "small"
        }
        if maxDimension <= 256 {
            return "medium"
        }
        return "large"
    }

    /// The daemon only has thumbnails for images and videos (task 1692).
    /// Folders, documents and anything without a parseable content type are
    /// NOT eligible — the caller answers "no thumbnail" without an IPC
    /// round trip, instead of surfacing a daemon-side error for every icon.
    ///
    /// Task 1699 review (PR #103 thread PRRT_kwDOSLX6Xs6oeNfK, P1): the sync
    /// pipeline stores MIME content types (`image/png` — `guess_mime_type` in
    /// engine_bridge.rs, forwarded verbatim by the FileProvider payload), so
    /// a plain `UTType(raw)` identifier parse rejected EVERY synced media
    /// file and no thumbnail was ever fetched. MIME converts via
    /// `UTType(mimeType:)`; the UTI parse stays as the fallback for callers
    /// that do carry a UTI (e.g. the system enumerator's own payloads).
    static func thumbnailEligible(kind: BeebeebItemKind, contentType: String?) -> Bool {
        guard kind == .file, let raw = contentType else {
            return false
        }
        let type = UTType(raw) ?? UTType(mimeType: raw)
        guard let type else {
            return false
        }
        return type.conforms(to: .image) || type.conforms(to: .movie) || type.conforms(to: .video)
    }
}

/// The observer we pass to the SYSTEM's materialized-set enumerator. Collects
/// identifiers; folders are what the filter tracks.
final class MaterializedSetCollector: NSObject, NSFileProviderEnumerationObserver {
    private(set) var itemIdentifiers: [String] = []
    private(set) var folderIdentifiers: Set<String> = []
    private(set) var nextPage: NSFileProviderPage?
    private(set) var finished = false

    // Task 1697 review fix: the page-completion channel the pagination loop
    // waits on. A FRESH semaphore per page: a stale signal from a page whose
    // wait timed out can never release a later page's wait.
    private var pageCompletion: DispatchSemaphore?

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
        for item in items {
            let id = item.itemIdentifier.rawValue
            itemIdentifiers.append(id)
            if item.contentType?.conforms(to: .folder) == true {
                folderIdentifiers.insert(id)
            }
        }
    }

    func finishEnumerating(upTo nextPage: NSFileProviderPage?) {
        self.nextPage = nextPage
        finished = nextPage == nil
        signalPageCompletion()
    }

    func finishEnumeratingWithError(_ error: Error) {
        // A failed materialized-set enumeration degrades to the PREVIOUS
        // in-memory set (fail-open filtering) rather than an empty one —
        // an empty set would over-report, which is safe, but persisting an
        // empty set over a good one could under-report later.
        finished = true
        nextPage = nil
        if error is BeebeebIPCError {
            // Not expected from the system enumerator; ignore.
        }
        _ = error
        signalPageCompletion()
    }

    func collectedFolderIdentifiers() -> Set<String> {
        folderIdentifiers
    }
}
