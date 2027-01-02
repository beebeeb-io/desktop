// Task 2275 L15: the daemon's `added_by_someone_else` reaches the Finder item, and so does `send_trouble`.
//
// Owns: decoding both fields, the single badge slot the first competes for, and the error the second becomes.
// Must not: change the sync-state badge priority.
// Tests: called from main.swift's runner.
import FileProvider
import Foundation

func runAddedBySomeoneElseChecks() {
    check("2275-L15: decodeItem reads `added_by_someone_else`, and an F item badges it") {
        let bridge = XPCBridge()
        let decoder = { (dict: [String: Any]) -> BeebeebProviderItem? in
            try? bridge.test_decodeItemsPayload(["FileProviderItems": ["items": [dict]]]).first
        }
        let base: [String: Any] = [
            "identifier": "f-added",
            "parent_identifier": "NSFileProviderRootContainerItemIdentifier",
            "filename": "someone-elses.txt",
            "kind": "file",
            "status": "cloud_only",
        ]
        let absent = decoder(base)
        try expect(absent?.addedBySomeoneElse == false, "absent added_by_someone_else defaults to false")
        let marked = decoder(base.merging(["added_by_someone_else": true]) { _, new in new })
        try expect(marked?.addedBySomeoneElse == true, "added_by_someone_else=true decodes")
        let item = FileProviderItem(model: marked!)
        try expect(
            item.decorations?.map(\.rawValue).contains(BeebeebProviderItem.decorationAddedBySomeoneElse) == true,
            "an F item the user did not add carries the Added-by-someone-else badge, got \(String(describing: item.decorations))"
        )
        // The badge slot is one: a sync-state badge wins over the L15 marker.
        let erroring = decoder(base.merging(["status": "error", "added_by_someone_else": true]) { _, new in new })
        let errorItem = FileProviderItem(model: erroring!)
        try expect(
            errorItem.decorations?.map(\.rawValue) == [BeebeebProviderItem.decorationError],
            "a sync-state badge keeps the single slot, got \(String(describing: errorItem.decorations))"
        )
    }

    // The item of a file with the daemon's `send_trouble` word, or without one.
    func itemWithTrouble(_ word: String?) throws -> FileProviderItem {
        var dict: [String: Any] = [
            "identifier": "f-trouble",
            "parent_identifier": "NSFileProviderRootContainerItemIdentifier",
            "filename": "report.txt",
            "kind": "file",
            "status": "local",
        ]
        dict["send_trouble"] = word
        let model = XPCBridge().test_decodeItemsPayload(["FileProviderItems": ["items": [dict]]]).first
        try expect(model != nil, "the item decodes")
        return FileProviderItem(model: model!)
    }

    check("send_trouble: an item without the word has no uploadingError and is uploaded") {
        let item = try itemWithTrouble(nil)
        try expect(item.uploadingError == nil, "no error, got \(String(describing: item.uploadingError))")
        try expect(item.isUploaded, "a local file without trouble is uploaded")
    }

    check("send_trouble: `no_room` is the system's own error for a full account") {
        let item = try itemWithTrouble("no_room")
        let error = item.uploadingError as NSError?
        try expect(error?.domain == NSFileProviderErrorDomain, "the system's domain, got \(String(describing: error))")
        try expect(
            error?.code == NSFileProviderError.insufficientQuota.rawValue,
            "insufficientQuota, got \(String(describing: error))"
        )
        try expect(!item.isUploaded, "a file there is no room for is not uploaded")
    }

    check("send_trouble: `stopped` says to open Beebeeb") {
        let item = try itemWithTrouble("stopped")
        let error = item.uploadingError as NSError?
        try expect(
            error?.code == NSFileProviderError.cannotSynchronize.rawValue,
            "cannotSynchronize, got \(String(describing: error))"
        )
        try expect(
            error?.localizedDescription == "Not sent. Open Beebeeb to see why. Nothing was lost.",
            "its words, got \(String(describing: error?.localizedDescription))"
        )
    }

    check("send_trouble: `only_here` says that this may be the only copy, and the system keeps it") {
        let item = try itemWithTrouble("only_here")
        let error = item.uploadingError as NSError?
        try expect(
            error?.code == NSFileProviderError.cannotSynchronize.rawValue,
            "cannotSynchronize, got \(String(describing: error))"
        )
        try expect(
            error?.localizedDescription
                == "Your account doesn’t have this file as it is on this Mac. This may be the only copy, so keep it here.",
            "its words, got \(String(describing: error?.localizedDescription))"
        )
        try expect(!item.isUploaded, "a file the account does not have is not uploaded")
    }
}
