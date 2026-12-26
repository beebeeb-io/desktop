import CoreServices
import FileProvider
import Foundation

// What others share with the person (the folder "Shared with me").
// Owns: the mark on a downloaded copy of such a file, and a save of one that carries the bytes it already has.
// Must not: decide what may be done with an item (the daemon's rights and words do).
// Tests: BeebeebFileProviderTests/SharedItemsTests.swift.

extension FileProviderExtension {
    /// The copy the system gets of a downloaded file. One from somebody else is marked as a download, so macOS asks before a
    /// program from it runs, as for a file from a browser. A mark that cannot be set never holds the file back.
    func handOffCopy(of model: BeebeebProviderItem, stagedAt staged: URL) throws -> URL {
        let copy = try copyToSystemTemporaryDirectory(stagedAt: staged)
        if model.fromAShare { Self.markAsDownload(copy) }
        return copy
    }

    /// The item, when a change of a shared file hands in the bytes it already has (the system does so after it started over):
    /// nothing changed and nothing is refused. `nil`: any other change.
    static func unchangedShared(
        _ fields: NSFileProviderItemFields,
        contents: URL?,
        item: () -> BeebeebProviderItem?
    ) -> BeebeebProviderItem? {
        guard fields.contains(.contents), !fields.contains(.filename), !fields.contains(.parentItemIdentifier),
            let contents, let now = item(), now.fromAShare, now.kind == .file,
            mayAlreadyExistAction(existing: now, contents: contents) == .returnExisting
        else { return nil }
        return now
    }

    static func markAsDownload(_ file: URL) {
        var file = file
        var values = URLResourceValues()
        values.quarantineProperties = [
            kLSQuarantineAgentNameKey as String: "Beebeeb",
            kLSQuarantineTypeKey as String: kLSQuarantineTypeOtherDownload as String,
        ]
        try? file.setResourceValues(values)
    }
}
