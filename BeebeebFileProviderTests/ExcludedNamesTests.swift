import FileProvider
import Foundation

// `ExcludedNames.swift`: the system is asked once per version of the list of names, and again after a failure.
// Called from FeatureChecks.swift's runner.

func runExcludedNamesChecks() {
    check("the excluded items are offered again once per version of the names, after a call that succeeded") {
        let suite = "excluded-names-\(UUID().uuidString)"
        guard let store = UserDefaults(suiteName: suite) else {
            return try expect(false, "no store")
        }
        defer { store.removePersistentDomain(forName: suite) }
        var asked: [NSError] = []
        var done: ((Error?) -> Void)?
        func answer(_ domain: String) {
            ExcludedNames.offerAgain(domain: domain, store: store) { error, completion in
                asked.append(error)
                done = completion
            }
        }
        answer("one")
        answer("one")
        try expect(asked.count == 1, "one call at a time, got \(asked.count)")
        try expect(asked[0].domain == NSFileProviderErrorDomain, "got \(asked[0])")
        try expect(asked[0].code == NSFileProviderError.excludedFromSync.rawValue, "got \(asked[0])")
        done?(NSFileProviderError(.serverUnreachable))
        answer("one")
        try expect(asked.count == 2, "a failed call is made again")
        done?(nil)
        answer("one")
        try expect(asked.count == 2, "remembered")
        answer("two")
        try expect(asked.count == 3, "each domain on its own")
        done?(nil)
    }
}
