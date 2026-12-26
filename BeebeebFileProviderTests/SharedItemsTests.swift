import FileProvider
import Foundation

// What others share with the person, in the extension (SharedItems.swift, MayAlreadyExist.swift).
//
// Owns: decoding `from_a_share`, a replayed create of a shared file, the refusals of the folder "Shared with me" with the
// daemon's words, and which changes directly in that folder the working set reports.
// Must not: decide what may be done with a shared item (the daemon does).
// Tests: called from FeatureChecks.swift's runner.

private let sharedFolderID = "namespace:shared_with_me"
private let folderWords = "Beebeeb makes this folder for what others share with you. It can't be changed."
private let lookOnlyWords = "What others share with you can only be looked at in Finder for now. Open it on the web to change it."

/// An item as the daemon sends it: a file directly in "Shared with me", with what `extra` says instead.
private func decoded(_ extra: [String: Any]) throws -> BeebeebProviderItem {
    let base: [String: Any] = [
        "identifier": "shared-1", "parent_identifier": sharedFolderID, "filename": "report.txt",
        "kind": "file", "status": "cloud_only", "capabilities": BeebeebProviderItem.read,
    ]
    guard let item = XPCBridge.decodeItem(base.merging(extra) { _, new in new }) else {
        throw TestFailure(description: "the item does not decode")
    }
    return item
}

/// The four words of a protected item, all the same, as the daemon sends them for a shared one.
private func refused(_ words: String) -> [String: Any] {
    [
        "protected": true, "protected_reason": words, "protected_rename_reason": words,
        "protected_move_reason": words, "protected_write_reason": words,
    ]
}

func runSharedItemsChecks() {
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent("shared-items-\(UUID().uuidString)")
    try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: dir) }
    func write(_ byte: UInt8, _ count: Int, _ name: String) throws -> URL {
        let url = dir.appendingPathComponent(name)
        try Data(repeating: byte, count: count).write(to: url)
        return url
    }

    check("shared: decodeItem reads `from_a_share`; without it an item is the person's own") {
        try expect(try !decoded([:]).fromAShare, "absent from_a_share is false")
        try expect(try !decoded(["from_a_share": false]).fromAShare, "from_a_share=false decodes")
        try expect(try decoded(["from_a_share": true]).fromAShare, "from_a_share=true decodes")
    }

    check("shared: a replayed file from a share is the same item with the same bytes, and refused with any other") {
        let same = try write(0x61, 120, "same.txt")
        let edited = try write(0x62, 120, "edited.txt")
        let longer = try write(0x61, 121, "longer.txt")
        let hash = try FileProviderExtension.sha256Hex(of: same)
        func action(_ contents: URL, shared: Bool, version: String) throws -> FileProviderExtension.MayAlreadyExistAction {
            let existing = try decoded(["from_a_share": shared, "size_bytes": 120, "content_version": version])
            return FileProviderExtension.mayAlreadyExistAction(existing: existing, contents: contents)
        }
        for (shared, different) in [
            (true, .refuse), (false, .uploadNewVersion),
        ] as [(Bool, FileProviderExtension.MayAlreadyExistAction)] {
            try expect(try action(same, shared: shared, version: "7:\(hash)") == .returnExisting, "the same bytes, shared \(shared)")
            try expect(try action(edited, shared: shared, version: "7:\(hash)") == different, "other bytes, shared \(shared)")
            try expect(try action(longer, shared: shared, version: "7:\(hash)") == different, "another size, shared \(shared)")
            try expect(try action(same, shared: shared, version: "7") == different, "no known hash, shared \(shared)")
        }
        // The daemon's own word for a shared file this Mac fetched: its content version has no hash.
        let fetched = try decoded(["from_a_share": true, "size_bytes": 120, "content_version": "7", "known_sha256": hash])
        try expect(
            FileProviderExtension.mayAlreadyExistAction(existing: fetched, contents: same) == .returnExisting, "the bytes this Mac fetched"
        )
        try expect(FileProviderExtension.mayAlreadyExistAction(existing: fetched, contents: edited) == .refuse, "other than it fetched")
        // The same for a save.
        func unchanged(_ fields: NSFileProviderItemFields, _ contents: URL) -> Bool {
            FileProviderExtension.unchangedShared(fields, contents: contents, item: { fetched }) != nil
        }
        try expect(unchanged(.contents, same), "a save of the same bytes changes nothing")
        try expect(!unchanged(.contents, edited), "a save of other bytes is a change")
        try expect(!unchanged([.contents, .filename], same), "a rename is a change")
    }

    check("shared: a refused replay queues nothing and answers with the daemon's words; an error of the lookup goes through") {
        let edited = try write(0x62, 120, "refused.txt")
        func failure(_ find: @escaping () throws -> BeebeebProviderItem?) throws -> String {
            do {
                _ = try FileProviderExtension.resolveMayAlreadyExist(
                    parent: NSFileProviderItemIdentifier(sharedFolderID), filename: "report.txt", kind: .file, contents: edited,
                    find: { _, _, _ in try find() },
                    queueNewVersion: { _ in throw TestFailure(description: "nothing is sent over somebody else's file") }
                )
            } catch BeebeebIPCError.daemonRejected(let words) {
                return words
            }
            throw TestFailure(description: "the replay must be refused")
        }
        let item: [String: Any] = ["from_a_share": true, "size_bytes": 120, "content_version": "7"]
        let withWords = try decoded(item.merging(refused(lookOnlyWords)) { _, new in new })
        try expect(try failure { withWords } == lookOnlyWords, "the daemon's words")
        let without = try decoded(item)
        try expect(try failure { without } == "This file belongs to somebody else.", "words of its own when the daemon sends none")
        try expect(try failure { throw BeebeebIPCError.daemonRejected("refused") } == "refused", "the lookup's own error")
        try expect(FileManager.default.fileExists(atPath: edited.path), "the file stays on the disk")
    }

    check("shared: only a daemon that does not know the child lookup is asked for the whole list; a refusal is the answer") {
        let old = "unknown variant `FindFileProviderChild`, expected one of `GetFileStatus`, `HydrateFile` at line 1 column 24"
        try expect(XPCBridge.isUnknownRequest(["message": old]), "a daemon from before the request")
        for answer in [["message": lookOnlyWords], ["message": "the engine could not answer; try again"], [:]] as [[String: Any]] {
            try expect(!XPCBridge.isUnknownRequest(answer), "an answer to the request: \(answer)")
        }
    }

    check("shared: the folder \"Shared with me\" refuses a delete, a rename, a move and new contents with its words") {
        let folder = try decoded(
            refused(folderWords).merging([
                "identifier": sharedFolderID, "parent_identifier": NSFileProviderItemIdentifier.rootContainer.rawValue,
                "filename": "Shared with me", "kind": "folder", "status": "local",
            ]) { _, new in new }
        )
        let delete = BeebeebProviderItem.protectedRefusal(model: { folder })
        try expect(
            delete?.domain == NSFileProviderErrorDomain && delete?.code == NSFileProviderError.deletionRejected.rawValue
                && delete?.localizedDescription == folderWords,
            "a delete is rejected with the words, got \(String(describing: delete))"
        )
        for field: NSFileProviderItemFields in [.filename, .parentItemIdentifier, .contents] {
            let refusal = BeebeebProviderItem.protectedRefusal(changedFields: field, newParent: .rootContainer, model: { folder })
            try expect(
                refusal?.domain == NSFileProviderErrorDomain && refusal?.code == NSFileProviderError.cannotSynchronize.rawValue
                    && refusal?.localizedDescription == folderWords,
                "refused for good with the words for \(field.rawValue), got \(String(describing: refusal))"
            )
        }
        try expect(BeebeebProviderItem.protectedRefusal(changedFields: .tagData, model: { folder }) == nil, "a tag goes ahead")
    }

    check("shared: a change directly in \"Shared with me\" is reported once the system has listed that folder") {
        let change = XPCBridge.DaemonChange(
            fileID: "shared-1", kind: "modified", oldParentID: nil, newParentID: nil, item: try decoded(["from_a_share": true])
        )
        for (materialized, reported) in [([sharedFolderID, "dir-1"], true), (["dir-1"], false)] as [(Set<String>, Bool)] {
            try expect(
                FileProviderEnumerator.changeBelongsToContainer(change, container: .workingSet, materialized: materialized) == reported,
                "reported must be \(reported) for \(materialized)"
            )
        }
    }
}
