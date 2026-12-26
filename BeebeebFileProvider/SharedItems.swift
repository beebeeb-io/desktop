import CoreServices
import FileProvider
import Foundation

// What others share with the person (the folder "Shared with me").
// Owns: the mark on a downloaded copy of such a file.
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
