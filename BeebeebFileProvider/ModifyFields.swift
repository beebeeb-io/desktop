import FileProvider
import Foundation

// The pure rules of `modifyItem`: its pending fields and its answer after a move into the Trash, kept out of
// FileProviderExtension.swift (LD-0113: that file is at its size ratchet, file-size-baseline.txt). Compiled into the
// extension (scripts/build-fileprovider-extension.sh takes BeebeebFileProvider/*.swift) and the framing tests
// (scripts/test-ipc-framing.sh lists it).
extension FileProviderExtension {
    /// The fields a modify reports as still pending (spec 2026-10-09 §7.2): a filename or
    /// parent the person changed that the item the app returned does not describe. Apple:
    /// "If a field in the returned item does not match the itemTemplate, and is not in the
    /// list of stillPendingFields, the value from the item will be propagated to the disk"
    /// (NSFileProviderReplicatedExtension.h, modifyItem). The app applies a save's name and
    /// parent in the save's accept, so with the app this extension ships in, this is empty.
    /// An app from another build (one still running across an update) may not, and its old
    /// name would undo the rename on disk; pending, the system sends the field again instead.
    /// A modify without contents reports nothing pending: the app gives the item its new place
    /// before it answers, or names the place the item really has when it cannot be moved there
    /// (a folder that is gone, or inside the item), and the system then puts it back there.
    static func modifyStillPendingFields(
        changedFields: NSFileProviderItemFields,
        hasContents: Bool,
        template: NSFileProviderItem,
        returned: NSFileProviderItem?
    ) -> NSFileProviderItemFields {
        guard hasContents, let returned else { return [] }
        var pending: NSFileProviderItemFields = []
        if changedFields.contains(.filename), returned.filename != template.filename {
            pending.insert(.filename)
        }
        if changedFields.contains(.parentItemIdentifier),
           returned.parentItemIdentifier != template.parentItemIdentifier {
            pending.insert(.parentItemIdentifier)
        }
        return pending
    }

    /// The answer to a move into the Trash, once the delete is in the app's queue: the item as the app has it now, in
    /// the Trash. An answer without an item takes it off the disk, so that is given only when the app does not have it
    /// any more. When the app cannot be asked the error goes back: the system tries again, and the item is in the Trash.
    static func answerAfterTrash(
        _ queueError: Error?,
        lookup: () throws -> BeebeebProviderItem
    ) -> (item: NSFileProviderItem?, error: Error?) {
        if let queueError { return (nil, queueError) }
        do {
            return (FileProviderItem(model: try lookup()), nil)
        } catch BeebeebIPCError.daemonRejected("not found") {
            return (nil, nil)
        } catch {
            return (nil, error)
        }
    }

    /// An edit that comes together with the move into the Trash goes into the app's queue first: the delete carries no
    /// contents. Gives the version the delete names. An item in the Trash already takes no save when the system asks
    /// again after a lost answer: the first call sent the contents, and the item has another version since. One that still
    /// has the version the edit was made on was put there elsewhere: the app is asked, and its refusal keeps the edit on
    /// this Mac.
    static func saveBeforeTrash(
        changedFields: NSFileProviderItemFields,
        contents: URL?,
        version: NSFileProviderItemVersion,
        lookup: () throws -> BeebeebProviderItem,
        save: (BeebeebProviderItem, URL) throws -> BeebeebProviderItem?
    ) throws -> NSFileProviderItemVersion {
        guard changedFields.contains(.contents), let contents else { return version }
        let now: BeebeebProviderItem
        do { now = try lookup() } catch BeebeebIPCError.daemonRejected("not found") { return version }
        guard now.kind == .file else { return version }
        if now.status == "trashing" || now.parentIdentifier == NSFileProviderItemIdentifier.trashContainer.rawValue {
            guard let held = now.contentVersion, Data(held.utf8) == version.contentVersion else { return version }
            if let known = contentHash(ofContentVersion: held), try sha256Hex(of: contents) == known { return version }
        }
        guard let token = try save(now, contents)?.contentVersion else { return version }
        return NSFileProviderItemVersion(contentVersion: Data(token.utf8), metadataVersion: version.metadataVersion)
    }
}
