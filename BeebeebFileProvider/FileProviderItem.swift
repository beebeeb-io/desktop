import CryptoKit
import FileProvider
import Foundation
import UniformTypeIdentifiers

enum BeebeebItemKind: String, Codable {
    case folder
    case file
}

struct BeebeebProviderItem: Codable {
    let identifier: String
    let parentIdentifier: String
    let filename: String
    let kind: BeebeebItemKind
    let sizeBytes: Int64
    let contentType: String?
    let status: String
    let capabilities: Int
    let versionIdentifier: String?
    // Task 1697: optional metadata from the daemon (absent = not reported;
    // `decodeItem` defaults everything so an older daemon stays compatible).
    let createdAt: Date?
    let modifiedAt: Date?
    /// Real child count for folders; `nil` for files.
    let childItemCount: Int64?
    /// contentVersion: changes only when the content identity changes.
    let contentVersion: String?
    /// metadataVersion: changes on rename/move/status — no re-download.
    let metadataVersion: String?
    /// Task 1698: the item's effective pin state (the daemon resolves
    /// pin_state + inherited_pin_state). Drives `contentPolicy`:
    /// `.downloadEagerlyAndKeepDownloaded` on pinned items (a pinned folder's
    /// children inherit it), the root's `.downloadLazily` governs everything
    /// else. The cross-device pin BACKEND is task 1683 — today the pin set is
    /// this device's own (`files.pin_state`), so the mapping is real but its
    /// inputs are local-only (task 1698 deviation 1).
    let pinned: Bool
    /// Task 2275 (L15): the daemon marks an F item the user did not add. It is
    /// surfaced as the "Added by someone else" badge when no sync-state badge
    /// takes the one slot Finder renders.
    let addedBySomeoneElse: Bool
    /// The item is one that others share with the person, or in a folder they share. The daemon decides it. What may be
    /// done with it comes in `capabilities` and the `protected` words, as for any other item.
    let fromAShare: Bool
    /// Of a shared file this Mac fetched: the SHA-256 of its current version. The content version of such a file has none.
    let knownSHA256: String?
    /// Why the file is not sent, in the daemon's word; nil while nothing is wrong.
    let sendTrouble: String?
    /// LD-0113 §6.3: the daemon's words for refusing the delete or trash, the rename and the move of
    /// a protected item (anything at or under the Backups root, Amendment 6).
    /// Present only on a protected item; core decides them, the daemon sends them.
    let protectedReason: String?
    let protectedRenameReason: String?
    let protectedMoveReason: String?
    /// LD-0113 Amendment 7: the words for a content change (a protected item is read-only).
    let protectedWriteReason: String?
    /// LD-0113 Amendment 8a: the Backups root, which carries the "Read-only" badge.
    let readOnlyBadge: Bool

    /// LD-0113: Finder offers no delete, trash, rename, move or New Folder for it. The daemon's
    /// `protected` flag, the one field for the fact (review #10); the words above are what to show.
    let isProtected: Bool

    static let read = 1 << 0
    static let write = 1 << 1
    static let rename = 1 << 2
    static let delete = 1 << 3
    /// .allowsAddingSubItems — task 1694. Bit 4, identical numbering to the
    /// Rust payload builder's CAP_ADD_SUBITEMS (crates/beebeeb-engine/src/ipc_socket/protocol.rs);
    /// the payload crosses the XPC bridge as this plain Int.
    static let addSubItems = 1 << 4
    /// .allowsReparenting — task 1697. Bit 5, same numbering as Rust's
    /// CAP_REPARENT. Without it Finder blocks dragging an item OUT (a move).
    static let reparent = 1 << 5
    /// .allowsTrashing — task 1697. Bit 6, same numbering as Rust's CAP_TRASH.
    /// Trash SEMANTICS (trashContainer handling) landed in task 1698 (ruling:
    /// full trash sync — see FileProviderExtension's modifyRoute/deleteItem).
    static let trash = 1 << 6

    // Task 1699: NSFileProviderItemDecorating identifiers. Each MUST be
    // declared in BeebeebFileProvider/Info.plist under
    // NSExtension.NSFileProviderDecorations (with its badge UTI declared in
    // UTImportedTypeDeclarations), or macOS drops the decoration silently.
    static let decorationError = "io.beebeeb.app.decoration.error"
    static let decorationConflict = "io.beebeeb.app.decoration.conflict"
    static let decorationTrashing = "io.beebeeb.app.decoration.trashing"
    static let decorationUploading = "io.beebeeb.app.decoration.uploading"
    static let decorationDownloading = "io.beebeeb.app.decoration.downloading"
    static let decorationAddedBySomeoneElse = "io.beebeeb.app.decoration.added-by-someone"
    /// LD-0113 Amendment 8a: the Backups root's badge; its Info.plist label is core's `MSG_BADGE`.
    static let decorationReadOnly = "io.beebeeb.app.decoration.read-only"

    /// The sync-state badge for a daemon `status` string — at most ONE
    /// identifier per item: macOS renders only the FIRST decoration in the
    /// Badge category, so a list would falsely promise more than Finder can
    /// show. Priority if statuses ever compose:
    /// error > conflict > trashing > uploading > downloading. Plain states
    /// (local, cloud_only) and unknown statuses carry no badge.
    static func decorationIdentifier(forStatus status: String) -> String? {
        switch status {
        case "error":
            return decorationError
        case "conflict":
            return decorationConflict
        case "trashing":
            return decorationTrashing
        case "uploading":
            return decorationUploading
        case "downloading":
            return decorationDownloading
        default:
            return nil
        }
    }

    /// The memberwise constructor with defaults for the 1697 fields, so
    /// existing call sites (and tests) stay unchanged.
    init(
        identifier: String,
        parentIdentifier: String,
        filename: String,
        kind: BeebeebItemKind,
        sizeBytes: Int64,
        contentType: String?,
        status: String,
        capabilities: Int,
        versionIdentifier: String?,
        createdAt: Date? = nil,
        modifiedAt: Date? = nil,
        childItemCount: Int64? = nil,
        contentVersion: String? = nil,
        metadataVersion: String? = nil,
        pinned: Bool = false,
        addedBySomeoneElse: Bool = false,
        fromAShare: Bool = false,
        knownSHA256: String? = nil,
        isProtected: Bool = false,
        protectedReason: String? = nil,
        protectedRenameReason: String? = nil,
        protectedMoveReason: String? = nil,
        protectedWriteReason: String? = nil,
        readOnlyBadge: Bool = false,
        sendTrouble: String? = nil
    ) {
        self.identifier = identifier
        self.parentIdentifier = parentIdentifier
        self.filename = filename
        self.kind = kind
        self.sizeBytes = sizeBytes
        self.contentType = contentType
        self.status = status
        self.capabilities = capabilities
        self.versionIdentifier = versionIdentifier
        self.createdAt = createdAt
        self.modifiedAt = modifiedAt
        self.childItemCount = childItemCount
        self.contentVersion = contentVersion
        self.metadataVersion = metadataVersion
        self.pinned = pinned
        self.addedBySomeoneElse = addedBySomeoneElse
        self.fromAShare = fromAShare
        self.knownSHA256 = knownSHA256
        self.isProtected = isProtected
        self.protectedReason = protectedReason
        self.protectedRenameReason = protectedRenameReason
        self.protectedMoveReason = protectedMoveReason
        self.protectedWriteReason = protectedWriteReason
        self.readOnlyBadge = readOnlyBadge
        self.sendTrouble = sendTrouble
    }

    /// Task 1701 (ruling: one root): the SINGLE root container, "Beebeeb",
    /// matching the Windows app: one root, with the person's own files and,
    /// while something is shared with them, the folder "Shared with me", an
    /// item of the daemon like any other.
    /// Root keeps READ | ADD_SUBITEMS (1694 semantics: drops into the root
    /// must keep working).
    static func root() -> BeebeebProviderItem {
        BeebeebProviderItem(
            identifier: NSFileProviderItemIdentifier.rootContainer.rawValue,
            parentIdentifier: NSFileProviderItemIdentifier.rootContainer.rawValue,
            filename: "Beebeeb",
            kind: .folder,
            sizeBytes: 0,
            contentType: nil,
            status: "local",
            capabilities: read | addSubItems,
            versionIdentifier: nil
        )
    }

    /// Task 1698 (trash ruling): the SYSTEM trash container. Apple's
    /// `supportsSyncingTrash` (default YES) makes macOS surface it as the
    /// Trash; its contents come from the daemon's trash-container
    /// enumeration (Trashing rows). The container itself is a system
    /// container — answered locally, always materialized, never
    /// created/renamed/deleted by us. Nothing is created in it
    /// (`createItem` refuses that), but items are moved into and out of it.
    static func trashContainer() -> BeebeebProviderItem {
        BeebeebProviderItem(
            identifier: NSFileProviderItemIdentifier.trashContainer.rawValue,
            parentIdentifier: NSFileProviderItemIdentifier.trashContainer.rawValue,
            filename: "Trash",
            kind: .folder,
            sizeBytes: 0,
            contentType: nil,
            status: "local",
            capabilities: read | addSubItems,
            versionIdentifier: nil
        )
    }
}

final class FileProviderItem: NSObject, NSFileProviderItem {
    let model: BeebeebProviderItem

    init(model: BeebeebProviderItem) {
        self.model = model
        super.init()
    }

    var itemIdentifier: NSFileProviderItemIdentifier {
        NSFileProviderItemIdentifier(model.identifier)
    }

    var parentItemIdentifier: NSFileProviderItemIdentifier {
        NSFileProviderItemIdentifier(model.parentIdentifier)
    }

    var filename: String {
        model.filename
    }

    var contentType: UTType {
        if model.kind == .folder {
            return .folder
        }
        // The app names a file's type as every device does (`image/jpeg`); a type of a folder is never a file's.
        if let raw = model.contentType, let type = UTType(raw) ?? UTType(mimeType: raw),
           !type.conforms(to: .directory), !type.conforms(to: .symbolicLink) {
            return type
        }
        return .data
    }

    var documentSize: NSNumber? {
        model.kind == .file ? NSNumber(value: model.sizeBytes) : nil
    }

    /// Task 1697: the real child count from the daemon (informational;
    /// Finder renders it in list views). The daemon sends it only for
    /// folders; a file's count stays nil.
    var childItemCount: NSNumber? {
        model.kind == .file ? nil : model.childItemCount.flatMap { NSNumber(value: $0) }
    }

    var creationDate: Date? {
        model.createdAt ?? model.modifiedAt
    }

    var contentModificationDate: Date? {
        model.modifiedAt
    }

    /// Task 1697: the version SPLIT. `contentVersion` must change ONLY when
    /// the content identity changes — a change forces a re-download and
    /// invalidates the thumbnail cache. `metadataVersion` covers
    /// mtime/size/parent/name so a rename no longer fakes a content change.
    /// The contentVersion also doubles as the write-key base version (the
    /// Rust write path parses its numeric prefix — see `parse_base_version_
    /// number` in engine_bridge.rs), so it stays `versionIdentifier`'s
    /// format and never becomes a bare hash.
    var itemVersion: NSFileProviderItemVersion {
        let content = model.contentVersion ?? model.versionIdentifier ?? "\(model.status):\(model.sizeBytes)"
        let metadata = model.metadataVersion ?? "\(model.status):\(model.sizeBytes)"
        return NSFileProviderItemVersion(contentVersion: Data(content.utf8), metadataVersion: Self.metadataVersion(metadata))
    }

    /// The system takes 128 bytes of a version at most, and a long file name is more: then its digest, with the words at its
    /// end as they are (`FileProviderExtension.wasInTrash` reads the item's status there).
    static func metadataVersion(_ text: String) -> Data {
        guard text.utf8.count > 128 else {
            return Data(text.utf8)
        }
        var words = ""
        for word in text.split(separator: ":").reversed() {
            guard word.utf8.allSatisfy({ (97...122).contains($0) || $0 == 45 || $0 == 95 }),
                  words.utf8.count + word.utf8.count < 63 else {
                break
            }
            words = ":\(word)\(words)"
        }
        let digest = SHA256.hash(data: Data(text.utf8)).map { String(format: "%02x", $0) }.joined()
        return Data((digest + words).utf8)
    }

    var isUploaded: Bool {
        // The system keeps a file that is not uploaded on the disk.
        if model.sendTrouble != nil { return false }
        switch model.status {
        case "uploading", "conflict", "error":
            return false
        default:
            return true
        }
    }

    /// Why the file is not sent; Finder shows it with the item. The system takes only its own two error domains here. For a
    /// full account it has its own sentence.
    var uploadingError: Error? {
        switch model.sendTrouble {
        case "no_room":
            return NSError(domain: NSFileProviderErrorDomain, code: NSFileProviderError.insufficientQuota.rawValue)
        case "account":
            return Self.notSent("Beebeeb can’t take changes for your account right now. Check your plan or payment. Nothing was lost.")
        case "stopped":
            return Self.notSent("Not sent. Open Beebeeb to see why. Nothing was lost.")
        case "only_here":
            return Self.notSent("Your account doesn’t have this file as it is on this Mac. This may be the only copy, so keep it here.")
        default:
            return nil
        }
    }

    private static func notSent(_ words: String) -> NSError {
        NSError(
            domain: NSFileProviderErrorDomain,
            code: NSFileProviderError.cannotSynchronize.rawValue,
            userInfo: [NSLocalizedDescriptionKey: words]
        )
    }

    var isDownloaded: Bool {
        model.kind != .file || model.status == "local"
    }

    var isMostRecentVersionDownloaded: Bool {
        isDownloaded
    }

    /// Task 1698 (contentPolicy, macOS 13+; our minimum is 14.0). The system
    /// evicts only items reported `isUploaded` with no local edits, so a
    /// materialized+uploaded item the user PINNED must say "keep me":
    /// `.downloadEagerlyAndKeepDownloaded`. The root (always here, never a
    /// system-managed item) reports `.downloadLazily` — dataless until opened
    /// is the single-root default. Everything else reports that same default
    /// itself, never `.inherited`: the daemon settles what a folder's items
    /// inherit, and an item a person took out of a kept folder must not be
    /// kept by that folder's policy.
    var contentPolicy: NSFileProviderContentPolicy {
        if model.identifier == NSFileProviderItemIdentifier.rootContainer.rawValue {
            return .downloadLazily
        }
        if model.pinned {
            return .downloadEagerlyAndKeepDownloaded
        }
        return .downloadLazily
    }

    var capabilities: NSFileProviderItemCapabilities {
        var result: NSFileProviderItemCapabilities = []
        if model.capabilities & BeebeebProviderItem.read != 0 {
            result.insert(.allowsReading)
        }
        if model.capabilities & BeebeebProviderItem.write != 0 {
            result.insert(.allowsWriting)
        }
        if model.capabilities & BeebeebProviderItem.rename != 0 {
            result.insert(.allowsRenaming)
        }
        if model.capabilities & BeebeebProviderItem.delete != 0 {
            result.insert(.allowsDeleting)
        }
        if model.capabilities & BeebeebProviderItem.addSubItems != 0 {
            // Task 1694: without this Finder refuses every drop INTO the item
            // (blocked icon) — it is the only flag that governs adding
            // sub-items.
            result.insert(.allowsAddingSubItems)
        }
        if model.capabilities & BeebeebProviderItem.reparent != 0 {
            // Task 1697: without this Finder blocks dragging an item OUT of
            // its parent (a move). Same bridge numbering as Rust CAP_REPARENT.
            result.insert(.allowsReparenting)
        }
        if model.capabilities & BeebeebProviderItem.trash != 0 {
            // Task 1697: without this Finder blocks drag-to-Trash. Trash
            // SEMANTICS (trashContainer handling) are task 1698's decision.
            result.insert(.allowsTrashing)
        }
        if model.isProtected {
            // LD-0113 §6.3, Amendment 6 ("Protect the whole tree"): whatever bits arrived, nothing at or
            // under Backups is deleted, trashed, renamed or moved from Finder, and nothing is added to
            // it (no New Folder, no drop into it). Amendment 7: nor written (read-only, contents
            // included). Reading and downloading stay.
            result.subtract([.allowsDeleting, .allowsTrashing, .allowsRenaming, .allowsReparenting, .allowsAddingSubItems, .allowsWriting])
        }
        return result
    }
}

extension BeebeebProviderItem {
    /// LD-0113 §6.3, the extension's second line behind the capabilities: the error a delete (no
    /// `changedFields`) or a modify of a protected item is refused with, carrying the daemon's words
    /// for that change; `nil` when it may go ahead. `model` is read only when the change is a delete,
    /// a trash, a rename, a move or (Amendment 7: Backups are read-only) a content change; a change of
    /// other metadata alone (a tag, the last-used date) goes ahead.
    static func protectedRefusal(
        changedFields: NSFileProviderItemFields? = nil,
        newParent: NSFileProviderItemIdentifier? = nil,
        model: () -> BeebeebProviderItem?
    ) -> NSError? {
        if let changedFields, !changedFields.contains(.filename), !changedFields.contains(.parentItemIdentifier),
            !changedFields.contains(.contents)
        {
            return nil
        }
        // One fact (review #10): the daemon's `protected` flag; the words are only what to show, and
        // without them the system's own text is shown.
        guard let item = model(), item.isProtected else {
            return nil
        }
        let deleteWords = item.protectedReason
        let shown = { (words: String?) in words.map { [NSLocalizedDescriptionKey: $0] } ?? [:] }
        guard let changedFields else {
            return NSError(
                domain: NSFileProviderErrorDomain,
                code: NSFileProviderError.deletionRejected.rawValue,
                userInfo: shown(deleteWords)
            )
        }
        let words: String?
        if changedFields.contains(.parentItemIdentifier) {
            words = newParent == .trashContainer ? deleteWords : (item.protectedMoveReason ?? deleteWords)
        } else if changedFields.contains(.filename) {
            words = item.protectedRenameReason ?? deleteWords
        } else {
            words = item.protectedWriteReason ?? deleteWords
        }
        // Definitive, as every other refusal here (`BeebeebIPCError.daemonRejected`): an error the system does not list is
        // retried without end.
        return NSError(
            domain: NSFileProviderErrorDomain, code: NSFileProviderError.cannotSynchronize.rawValue, userInfo: shown(words)
        )
    }
}

// Task 1699: sync-state badges. The system consults `decorations` when it
// paints the item's icon; identifiers must exist in Info.plist's
// NSFileProviderDecorations with a UTImportedTypeDeclarations badge UTI
// whose icon ships in the bundle (BeebeebFileProvider/Resources/*.png,
// copied by scripts/build-fileprovider-extension.sh).
extension FileProviderItem: NSFileProviderItemDecorating {
    var decorations: [NSFileProviderItemDecorationIdentifier]? {
        // One badge slot: a sync-state badge wins; then the Backups root's "Read-only" (LD-0113
        // Amendment 8a); otherwise an F item the user did not add says so (task 2275 L15).
        let identifier = BeebeebProviderItem.decorationIdentifier(forStatus: model.status)
            ?? (model.readOnlyBadge ? BeebeebProviderItem.decorationReadOnly : nil)
            ?? (model.addedBySomeoneElse ? BeebeebProviderItem.decorationAddedBySomeoneElse : nil)
        guard let identifier else {
            return nil
        }
        return [NSFileProviderItemDecorationIdentifier(identifier)]
    }
}
