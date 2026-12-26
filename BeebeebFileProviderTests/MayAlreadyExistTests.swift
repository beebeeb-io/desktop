import FileProvider
import Foundation

// drive-macos-89: a `.mayAlreadyExist` create keeps an offline edit (MayAlreadyExist.swift).
//
// Owns: the folder / equal file / edited file outcomes, the content-version hash parse, and what a move into the Trash
// and a delete from it read and answer (main.swift is at its size limit).
// Tests: called from FeatureChecks.swift's runner.

func runMayAlreadyExistChecks() {
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent("dm89-\(UUID().uuidString)")
    try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: dir) }
    let serverBytes = Data(repeating: 0x61, count: 120) // item1697's sizeBytes
    let serverHash = (try? FileProviderExtension.sha256Hex(of: write(serverBytes, "server.txt", in: dir))) ?? ""
    let server = item1697Versions(content: "7:\(serverHash)", metadata: "m1")
    let parent = NSFileProviderItemIdentifier("namespace:my_files")

    // Replays one create of report.txt; returns the completion and the items it queued as a new version.
    // `find` answers as the daemon's FindFileProviderChild does: the child with that name and kind.
    func replay(_ contents: URL?, kind: BeebeebItemKind = .file, listed: [BeebeebProviderItem]) throws
        -> (FileProviderExtension.QueuedWriteCompletion?, [String])
    {
        var queued: [String] = []
        let answer = try FileProviderExtension.resolveMayAlreadyExist(
            parent: parent, filename: "report.txt", kind: kind, contents: contents,
            find: { _, name, kind in listed.first { $0.filename == name && $0.kind == kind } },
            queueNewVersion: { existing in
                queued.append(existing.identifier)
                return WriteQueueResult(item: item1697Versions(content: "8:local", metadata: "m2"), ignored: false, message: "queued")
            }
        )
        return (answer?.completion, queued)
    }

    check("dm89: an offline-edited file replayed with mayAlreadyExist is uploaded as a new version, never dropped") {
        // Same size, different bytes: only the hash tells them apart.
        let edited = try write(Data(repeating: 0x62, count: 120), "edited.txt", in: dir)
        let (completion, queued) = try replay(edited, listed: [server])
        try expect(queued == ["1697-item"], "the edit must be queued as a new version of the server item, queued \(queued)")
        let version = completion?.item.map { String(decoding: $0.itemVersion!.contentVersion, as: UTF8.self) }
        try expect(version == "8:local" && completion?.error == nil, "the queued version is returned, got \(String(describing: version))")
        try expect(completion?.shouldFetchContent == false, "the server's bytes must never be fetched over the edit")
        try expect(try Data(contentsOf: edited) == Data(repeating: 0x62, count: 120), "the local bytes stay as they were")
        // A different size, and a server version without a hash, also upload.
        let longer = try write(Data(repeating: 0x61, count: 121), "longer.txt", in: dir)
        try expect(try replay(longer, listed: [server]).1 == ["1697-item"], "a different size is an edit")
        let unhashed = item1697Versions(content: "7", metadata: "m1")
        let same = try write(serverBytes, "same.txt", in: dir)
        try expect(try replay(same, listed: [unhashed]).1 == ["1697-item"], "bytes that cannot be shown equal are uploaded")
    }

    check("dm89: an equal file returns the server item; a folder matches as before; no match creates") {
        let same = try write(serverBytes, "same.txt", in: dir)
        let (equal, queued) = try replay(same, listed: [server])
        try expect(equal?.item?.itemIdentifier.rawValue == "1697-item" && queued.isEmpty, "an equal file is the server item")
        let folder = item1697(capabilities: 0, kind: .folder)
        let (matched, folderQueued) = try replay(nil, kind: .folder, listed: [folder])
        try expect(matched?.item?.itemIdentifier.rawValue == "1697-item" && folderQueued.isEmpty, "a folder matches by name and kind")
        let (none, noneQueued) = try replay(same, listed: [])
        try expect(none == nil && noneQueued.isEmpty, "no server item: the create goes ahead")
    }

    check("mac258: the check asks the daemon for the one child by parent, name and kind; another item is never used") {
        var asked: [String] = []
        func find(_ answer: BeebeebProviderItem?) -> (NSFileProviderItemIdentifier, String, BeebeebItemKind) throws -> BeebeebProviderItem? {
            { parent, name, kind in
                asked.append("\(parent.rawValue)|\(name)|\(kind.rawValue)")
                return answer
            }
        }
        let folder = item1697(capabilities: 0, kind: .folder)
        let matched = try FileProviderExtension.resolveMayAlreadyExist(
            parent: parent, filename: folder.filename, kind: .folder, contents: nil, find: find(folder),
            queueNewVersion: { _ in throw BeebeebIPCError.daemonUnavailable }
        )
        try expect(asked == ["namespace:my_files|\(folder.filename)|folder"], "one question, by parent, name and kind: \(asked)")
        try expect(matched?.action == .returnExisting && matched?.completion.item?.itemIdentifier.rawValue == "1697-item", "the folder is the server's")
        // An answer under another name or kind is no match: the create goes ahead, nothing is returned in its place.
        let wrongName = try FileProviderExtension.resolveMayAlreadyExist(
            parent: parent, filename: "other-\(folder.filename)", kind: .folder, contents: nil, find: find(folder),
            queueNewVersion: { _ in throw BeebeebIPCError.daemonUnavailable }
        )
        let wrongKind = try FileProviderExtension.resolveMayAlreadyExist(
            parent: parent, filename: folder.filename, kind: .file, contents: nil, find: find(folder),
            queueNewVersion: { _ in throw BeebeebIPCError.daemonUnavailable }
        )
        try expect(wrongName == nil && wrongKind == nil, "another item is not the one being created")
        // An edited file is answered as a new version, and says so for the log.
        let edited = try write(Data(repeating: 0x62, count: 120), "edited-258.txt", in: dir)
        let upload = try FileProviderExtension.resolveMayAlreadyExist(
            parent: parent, filename: server.filename, kind: .file, contents: edited, find: find(server),
            queueNewVersion: { _ in WriteQueueResult(item: item1697Versions(content: "8:local", metadata: "m2"), ignored: false, message: "queued") }
        )
        try expect(upload?.action == .uploadNewVersion, "an edit is a new version")
    }

    check("mac258: the create log lines carry closed values only") {
        try expect(
            ExtensionLog.createBeginLine(options: 0, kind: .folder) == .init(options: 0, kind: "folder")
                && ExtensionLog.createBeginLine(options: 1, kind: .file) == .init(options: 1, kind: "file"),
            "create begin: the options and the kind"
        )
        try expect(
            ExtensionLog.createAnsweredLine(ms: 12, outcome: .queued, error: nil) == .init(ms: 12, outcome: "queued", error: nil),
            "a queued create"
        )
        try expect(ExtensionLog.createAnsweredLine(ms: 3, outcome: .newVersion, error: nil).outcome == "new_version", "new_version")
        try expect(ExtensionLog.createAnsweredLine(ms: -5, outcome: .existing, error: nil).ms == 0, "a clock step never logs a negative time")
        let unreachable = NSError(domain: NSFileProviderErrorDomain, code: NSFileProviderError.serverUnreachable.rawValue)
        let failed = ExtensionLog.createAnsweredLine(ms: 40, outcome: .queued, error: unreachable)
        try expect(
            failed == .init(ms: 40, outcome: "error", error: .init(domain: NSFileProviderErrorDomain, code: -1004)),
            "an error is outcome=error with its code, whatever the path, got \(failed)"
        )
    }

    check("mac258: an item without a name is never handed to the system") {
        var raw: [String: Any] = [
            "identifier": "23a2769b-d8c0-490e-bcd6-497cf8410f30", "parent_identifier": "p",
            "filename": "a.txt", "kind": "file", "status": "local",
        ]
        try expect(XPCBridge.decodeItem(raw)?.filename == "a.txt", "a named item decodes")
        raw["filename"] = ""
        try expect(XPCBridge.decodeItem(raw) == nil, "a nameless item is left out (the system stops the extension for one)")
    }

    check("dm89: the content-version hash parse and the local SHA-256") {
        let hex = String(repeating: "ab", count: 32)
        try expect(FileProviderExtension.contentHash(ofContentVersion: "7:\(hex.uppercased())") == hex, "{v}:{hash} carries the hash")
        for bad in [nil, "7", "0:\(hex)", "7:abc", "7:1700000100:120", "x:\(hex)"] as [String?] {
            try expect(FileProviderExtension.contentHash(ofContentVersion: bad) == nil, "no hash in \(String(describing: bad))")
        }
        let abc = try write(Data("abc".utf8), "abc.txt", in: dir)
        try expect(
            try FileProviderExtension.sha256Hex(of: abc) == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "SHA-256 of \"abc\""
        )
    }

    check("trash: a delete is for good only when the version names an item in the Trash, whatever marks follow the status") {
        func inTrash(_ metadata: String) -> Bool {
            FileProviderExtension.wasInTrash(
                NSFileProviderItemVersion(contentVersion: Data("7".utf8), metadataVersion: Data(metadata.utf8))
            )
        }
        try expect(!inTrash("1:2:p:a.txt:local:trashable:movable"), "a live item goes to the Trash first")
        try expect(inTrash("1:2:p:Docs:trashing:whole:movable"), "a folder in the Trash is deleted for good")
    }

    check("trash: a delete the app did not take answers with that error and asks nothing") {
        var asked = 0
        let answer = FileProviderExtension.answerAfterTrash(BeebeebIPCError.daemonUnavailable) {
            asked += 1
            return server
        }
        guard case .daemonUnavailable? = answer.error as? BeebeebIPCError else {
            throw TestFailure(description: "the queue's error is the answer, got \(String(describing: answer.error))")
        }
        try expect(answer.item == nil && asked == 0, "no item, and no lookup")
    }

    check("trash: a queued delete answers with the item, so it stays on the disk") {
        let answer = FileProviderExtension.answerAfterTrash(nil) { server }
        try expect(answer.item?.itemIdentifier.rawValue == "1697-item" && answer.error == nil, "the item as the app has it")
    }

    check("trash: an item the app no longer has is answered without item and without error") {
        let answer = FileProviderExtension.answerAfterTrash(nil) { throw BeebeebIPCError.daemonRejected("not found") }
        try expect(answer.item == nil && answer.error == nil, "it may leave the disk")
    }

    check("trash: a lookup that fails answers with its error, never as a missing item") {
        for failure in [BeebeebIPCError.daemonUnavailable, .daemonRejected("busy")] {
            let answer = FileProviderExtension.answerAfterTrash(nil) { throw failure }
            try expect(answer.item == nil && answer.error != nil, "the system asks again after \(failure)")
        }
    }

    let editedVersion = NSFileProviderItemVersion(contentVersion: Data("7:old".utf8), metadataVersion: Data("m1".utf8))
    let edited = dir.appendingPathComponent("edited.txt")

    check("trash: contents that come with the move are saved once, and the delete names the saved version") {
        var saved = 0
        let base = try FileProviderExtension.saveBeforeTrash(
            changedFields: [.contents, .parentItemIdentifier], contents: edited, version: editedVersion,
            lookup: { server },
            save: { _, url in
                saved += 1
                try expect(url == edited, "the contents the system handed over")
                return item1697Versions(content: "8:local", metadata: "m2")
            }
        )
        try expect(saved == 1, "saved once, got \(saved)")
        try expect(base.contentVersion == Data("8:local".utf8), "the version of the saved item")
        try expect(base.metadataVersion == editedVersion.metadataVersion, "the metadata version as it came")
    }

    check("trash: an item in the Trash already takes no save") {
        var saved = 0
        func trashed(_ content: String) -> BeebeebProviderItem {
            BeebeebProviderItem(
                identifier: server.identifier, parentIdentifier: NSFileProviderItemIdentifier.trashContainer.rawValue,
                filename: server.filename, kind: .file, sizeBytes: server.sizeBytes, contentType: server.contentType,
                status: "trashing", capabilities: server.capabilities, versionIdentifier: server.versionIdentifier,
                contentVersion: content
            )
        }
        let base = try FileProviderExtension.saveBeforeTrash(
            changedFields: [.contents, .parentItemIdentifier], contents: edited, version: editedVersion,
            lookup: { trashed("8:local") },
            save: { _, _ in
                saved += 1
                return nil
            }
        )
        try expect(saved == 0 && base.contentVersion == editedVersion.contentVersion, "no save, and the version as it came")
        // Put in the Trash elsewhere: it still has the version the edit was made on, and the app's refusal goes back.
        var refused = false
        do {
            _ = try FileProviderExtension.saveBeforeTrash(
                changedFields: [.contents, .parentItemIdentifier], contents: edited, version: editedVersion,
                lookup: { trashed("7:old") },
                save: { _, _ in throw BeebeebIPCError.daemonRejected("in the Trash") }
            )
        } catch BeebeebIPCError.daemonRejected {
            refused = true
        }
        try expect(refused, "the edit is not dropped without a word")
    }

    check("trash: a move without contents asks nothing and saves nothing") {
        var asked = 0
        let base = try FileProviderExtension.saveBeforeTrash(
            changedFields: [.parentItemIdentifier], contents: nil, version: editedVersion,
            lookup: {
                asked += 1
                return server
            },
            save: { _, _ in
                asked += 1
                return nil
            }
        )
        try expect(asked == 0 && base.contentVersion == editedVersion.contentVersion, "neither a lookup nor a save")
    }

    check("trash: a save the app did not take is the error, so nothing is deleted") {
        var failure: Error?
        do {
            _ = try FileProviderExtension.saveBeforeTrash(
                changedFields: [.contents, .parentItemIdentifier], contents: edited, version: editedVersion,
                lookup: { server },
                save: { _, _ in throw BeebeebIPCError.daemonUnavailable }
            )
        } catch {
            failure = error
        }
        guard case .daemonUnavailable? = failure as? BeebeebIPCError else {
            throw TestFailure(description: "the save's error goes on, got \(String(describing: failure))")
        }
    }
}

private func write(_ data: Data, _ name: String, in dir: URL) throws -> URL {
    let url = dir.appendingPathComponent(name)
    try data.write(to: url)
    return url
}
