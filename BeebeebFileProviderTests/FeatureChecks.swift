// The per-feature check files, run from one line of main.swift. Each file's runner is called here in the order it was added.

func runFeatureChecks() {
    runAddedBySomeoneElseChecks()
    runProtectedItemChecks()
    runMayAlreadyExistChecks()
    runExcludedNamesChecks()
    runSharedItemsChecks()
}
