//! How SQLite answers the questions that the tick, the heartbeat and the walk ask of `files`: by an index of the few
//! rows it is about, never by reading the whole table. In a small account a whole read takes a few milliseconds, so
//! nobody sees it there. A new question on a clock gets its line in [`questions`].

use super::*;

/// The tray's list, the one question that may walk `idx_files_modified_at`: its `LIMIT` ends the walk.
const NEWEST: &str = "the newest files of the tray";

/// The indexes a question may read from end to end: they hold only the few rows that are asked for.
const SMALL_INDEXES: [&str; 6] = [
    "idx_files_behind",
    "idx_files_marked_stale",
    "idx_files_name_unreadable",
    "idx_files_pinned",
    "idx_files_pinned_with_folder",
    "idx_files_stale_copies",
];

/// `(name, SQL text, why it may read all)`. The text is the one the code runs, by its `const` or `fn`, never a copy.
fn questions() -> Vec<(&'static str, String, Option<&'static str>)> {
    vec![
        ("the kept files to fetch", kept::kept_to_fetch_sql(false), None),
        ("the kept files to fetch, failed ones too", kept::kept_to_fetch_sql(true), None),
        ("the stale ranges", stale_ranges::stale_ranges_sql(), None),
        ("the marked stale ranges", stale_ranges::marked_stale_ranges_sql(), None),
        ("the copies behind their version", stale_copies::stale_agreed_copies_sql(), None),
        ("files_needing_identity", cf_streaming::FILES_NEEDING_IDENTITY_SQL.into(), None),
        ("the heartbeat's sums", files::FILE_TOTALS_SQL.into(), None),
        ("the mark of files", files_mark::FILES_MARK_SQL.into(), None),
        ("the touched rows, whether all are there", files_touched::touched_span_sql(), None),
        ("the touched rows, their ids", files_touched::TOUCHED_IDS_SQL.into(), None),
        ("overview_rows_of, one id", files_touched::overview_rows_of_sql(1), None),
        ("overview_rows_of, a full lot", files_touched::overview_rows_of_sql(500), None),
        ("overview_rows_in", files_touched::overview_rows_in_sql(), None),
        ("the moved places in a folder", moved_places::LIVE_MOVED_PLACES_SQL.into(), None),
        ("the moved places, their row paths", moved_places::MOVED_ROW_PATHS_SQL.into(), None),
        ("the moved places, their entries", moved_places::MOVED_ENTRIES_SQL.into(), None),
        ("the unreadable names, their ids", name_unreadable::UNREADABLE_NAME_IDS_SQL.into(), None),
        ("the unreadable names, how many", name_unreadable::UNREADABLE_NAME_COUNT_SQL.into(), None),
        ("the row by path", FILE_BY_PATH_SQL.into(), None),
        ("the row by path, every column", FILE_ROW_BY_PATH_SQL.into(), None),
        (NEWEST, files::newest_file_rows_sql(), None),
        ("the lot of the photo days", photo_days::PHOTO_DAYS_LOT_SQL.into(), None),
        ("below a switched folder", cache::settle_below_sql(), None),
        ("the children of one folder", cache::settle_children_sql(1), None),
        ("the children of a lot of folders", cache::settle_children_sql(500), None),
        ("set the inherited mark of a lot of rows", cache::settle_set_sql("pinned", 500), None),
        ("the rows below a switched folder, by path", cache::settle_path_ids_sql(false), None),
        ("the own rows below a switched folder, by path", cache::settle_path_ids_sql(true), None),
        ("set the mark and time of a lot of rows", cache::settle_path_set_sql(500), None),
        ("what was taken out of a keep, by path", cache::settle_clear_ids_sql(false), None),
        ("what was taken out of an own keep, by path", cache::settle_clear_ids_sql(true), None),
        ("give a lot of rows their folder's mark", cache::settle_inherit_sql(500), None),
        ("what no longer follows a kept folder", cache::settle_unpin_sql(), None),
        ("what was kept before the log said so", cache::settle_untold_sql(), None),
        ("the kept rows, by their own pin", cache::PINNED_ROWS_SQL.into(), None),
        ("the rows written since the settlement last ran", cache::SETTLE_TOUCHED_ROWS_SQL.into(), None),
        ("one row by id", cache::PIN_ROW_SQL.into(), None),
        ("the rows written since, how many", cache::TOUCHED_COUNT_SQL.into(), None),
        ("the highest line files_touched handed out", cache::TOUCHED_SEQ_SQL.into(), None),
        ("the highest line files_touched holds", cache::TOUCHED_MAX_SQL.into(), None),
    ]
}

/// The lines of the plan of `sql`, with every parameter `bound` (`None`: NULL, as for the top of the tree).
fn plan_of(conn: &Connection, sql: &str, bound: Option<&str>) -> Vec<String> {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    for at in 1..=stmt.parameter_count() {
        stmt.raw_bind_parameter(at, bound).unwrap();
    }
    let mut lines = stmt.raw_query();
    let mut plan = Vec::new();
    while let Some(line) = lines.next().unwrap() {
        plan.push(line.get(3).unwrap());
    }
    plan
}

/// What `sql` calls the table `files`, as a plan names it: `files`, or the name behind it (`files AS f`, `files f`).
fn names_of_files(sql: &str) -> Vec<&str> {
    let words: Vec<&str> = sql
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
        .collect();
    let mut names = vec!["files"];
    for (at, pair) in words.windows(2).enumerate() {
        if pair[1] == "files" && matches!(pair[0], "FROM" | "JOIN") {
            let behind = words[at + 2..].iter().find(|word| **word != "AS");
            // The words of SQL are written in capitals here, a name is not.
            names.extend(behind.filter(|word| word.starts_with(|c: char| c.is_ascii_lowercase())));
        }
    }
    names
}

/// The first line of `plan` that reads all of `files`, or nearly all.
fn whole_read<'a>(name: &str, sql: &str, plan: &'a [String]) -> Option<&'a str> {
    let files = names_of_files(sql);
    plan.iter().map(String::as_str).find(|line| {
        let mut words = line.split(' ');
        let (step, table) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
        if !files.contains(&table) {
            return false;
        }
        let index = line.split_once(" INDEX ").and_then(|(_, rest)| rest.split(' ').next()).unwrap_or_default();
        let small = SMALL_INDEXES.contains(&index)
            || line.contains("USING COVERING INDEX idx_files_totals")
            || (name == NEWEST && index == "idx_files_modified_at");
        // `idx_status` finds the online-only rows by a SEARCH, and in a large account those are nearly all. An
        // automatic index is made from every row, each time.
        (step == "SCAN" && !small)
            || (index == "idx_status" && sql.contains("cloud_only"))
            || line.contains(" AUTOMATIC ")
    })
}

#[test]
fn no_question_on_a_clock_reads_the_whole_table() {
    let dir = tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let conn = db.0.lock().unwrap();
    // Without statistics (`ANALYZE` is never run) SQLite makes the same plan for an empty table as for a full one.
    assert!(
        !conn.table_exists(None, "sqlite_stat1").unwrap(),
        "the database has statistics: plans then depend on the rows, and an empty table proves nothing here"
    );
    let mut red = Vec::new();
    for (name, sql, may_read_all) in questions() {
        if name == NEWEST {
            assert!(sql.contains(" LIMIT "), "{name}: without a LIMIT it walks every row of idx_files_modified_at");
        }
        for bound in [None, Some("x")] {
            let plan = plan_of(&conn, &sql, bound);
            assert!(!plan.is_empty(), "{name}: no plan");
            if let (Some(line), None) = (whole_read(name, &sql, &plan), may_read_all) {
                red.push(format!("{name}: {line}"));
                break;
            }
        }
    }
    assert!(
        red.is_empty(),
        "asked on a clock and reads all of `files`, or nearly all: give it an index of the rows it is about, or say in \
         `questions` why it may read all:\n{}",
        red.join("\n")
    );
}

/// The check itself: texts that read everything are seen, also under another name and through `idx_status`.
#[test]
fn a_question_that_reads_everything_is_seen() {
    let dir = tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    let conn = db.0.lock().unwrap();
    for sql in [
        "SELECT * FROM files WHERE size_bytes > 5",
        "SELECT * FROM files AS f WHERE f.size_bytes > 5",
        "SELECT * FROM files f WHERE f.size_bytes > 5",
        "SELECT * FROM files ORDER BY modified_at DESC LIMIT 5",
        "SELECT * FROM files WHERE status = 'cloud_only'",
    ] {
        let plan = plan_of(&conn, sql, None);
        assert!(whole_read("another question", sql, &plan).is_some(), "{sql}: {plan:?}");
    }
}
