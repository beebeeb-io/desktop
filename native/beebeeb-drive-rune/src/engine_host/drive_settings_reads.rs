//! What Drive's settings read from the engine and the local state: the Bandwidth pane's limits and traffic, the Sync
//! pane's sizes, the folder tree and the Storage insights. Split from `drive_settings` (its module doc has the
//! rules); the names other modules use are re-exported from there.

use super::*;

/// The limits from the settings file, and the last 20 hours of traffic from `account`'s local state (not handed
/// out, or another account's: no traffic). `None`: the limits could not be read, or the account left.
pub(crate) fn read_bandwidth<E: DriveEngine>(engine: &E, account: &str) -> Option<(TransferLimits, Option<History>)> {
    if !still_for(engine, account) {
        return None;
    }
    let limits = engine.limits().ok()?;
    let now = chrono::Local::now();
    let since = now.timestamp() - TRAFFIC_HOURS * 3_600;
    let samples = engine
        .local_state(|db| db.get_bandwidth_history_since(since).ok())
        .ok()
        .flatten();
    Some((limits, samples.map(|samples| history_of(&samples, now))))
}

/// The last 20 hours in buckets of 20 minutes, oldest first, the last bucket ending at `now`. No sample at all:
/// the empty history ("nothing recorded yet").
pub(crate) fn history_of(samples: &[BandwidthSample], now: chrono::DateTime<chrono::Local>) -> History {
    use chrono::Timelike;
    if samples.is_empty() {
        return History::default();
    }
    let bucket = BUCKET_MINUTES * 60;
    let buckets = (TRAFFIC_HOURS * 3_600 / bucket) as usize;
    let start = now.timestamp() - TRAFFIC_HOURS * 3_600;
    let (mut up, mut down) = (vec![0u64; buckets], vec![0u64; buckets]);
    for sample in samples {
        let Ok(i) = usize::try_from((sample.sampled_at - start).div_euclid(bucket)) else {
            continue;
        };
        if let (Some(up), Some(down)) = (up.get_mut(i), down.get_mut(i)) {
            *up = up.saturating_add(sample.up_bytes);
            *down = down.saturating_add(sample.down_bytes);
        }
    }
    let total = |bytes: &[u64]| size_words(i64::try_from(bytes.iter().sum::<u64>()).unwrap_or(i64::MAX));
    let mb = |bytes: &[u64]| bytes.iter().map(|b| *b as f32 / 1e6).collect::<Vec<f32>>();
    let (up_mb, down_mb) = (mb(&up), mb(&down));
    let most = up_mb.iter().chain(&down_mb).copied().fold(0.0_f32, f32::max);
    let first = now - chrono::Duration::seconds(TRAFFIC_HOURS * 3_600);
    History {
        up_total: total(&up),
        down_total: total(&down),
        // The axis ends on the next hundred megabytes over the busiest bucket (at least one hundred).
        top_mb: ((most / 100.0).ceil() * 100.0).max(100.0),
        starts_at: first.hour() * 60 + first.minute(),
        bucket_minutes: BUCKET_MINUTES as u32,
        starts_days_ago: u32::try_from((now.date_naive() - first.date_naive()).num_days()).unwrap_or(0),
        up_mb,
        down_mb,
    }
}

/// A speed limit as the pane counts it (megabits per second) in the unit the engine's transfer paths work in (KiB
/// per second). No limit is 0. Never 0 for a limit that was asked for.
pub(crate) fn kib_per_s(mbps: Option<u32>) -> u64 {
    mbps.map_or(0, |mbps| (u64::from(mbps) * 125_000 / 1_024).max(1))
}

/// The stored speed limit in megabits per second, to the nearest (at least 1); 0 is no limit.
pub(crate) fn mbps(kib_per_s: u64) -> Option<u32> {
    (kib_per_s > 0).then(|| u32::try_from(((kib_per_s * 1_024 + 62_500) / 125_000).max(1)).unwrap_or(u32::MAX))
}

pub(super) fn read_local<E: DriveEngine>(engine: &E, platform: &dyn Platform, account: &str, send: &dyn Fn(Answer)) {
    read_local_with(engine, platform, account, send, crate::engine_host::macos_downloaded::system());
}

/// [`read_local`] with the system's account of what is downloaded (a Mac's; `None`: the engine's cache is the truth).
pub(super) fn read_local_with<E: DriveEngine>(
    engine: &E,
    platform: &dyn Platform,
    account: &str,
    send: &dyn Fn(Answer),
    system: Option<&dyn crate::engine_host::macos_downloaded::Materialisation>,
) {
    send(Answer::OpenAtLogin(platform.autostart_enabled().ok()));
    if !still_for(engine, account) {
        // Locked, signed out or another account: no folder name stays in memory.
        send(Answer::OnThisPc(None));
        send(Answer::Keep(Keep::Failed));
        return;
    }
    // A Mac's downloaded copies are the system's materialised items; the engine's cache holds none of them.
    let system_copies = system.and_then(|source| crate::engine_host::macos_downloaded::copies(engine, source).ok());
    let nothing = || {
        // Not this account's state (task 2488): nothing.
        send(Answer::OnThisPc(None));
        send(Answer::Keep(Keep::Failed));
    };
    let unreadable = || {
        log("drive settings: the local state could not be read");
        send(Answer::Keep(Keep::Failed));
    };
    // The figures and the limit first and alone: the tree reads every row, and the page does not wait for it.
    match owned(engine.local_state(|db| on_this_pc(engine, db, system_copies.as_deref()))) {
        Ok(Some(on_pc)) => send(Answer::OnThisPc(Some(on_pc))),
        Ok(None) => return nothing(),
        Err(_) => return unreadable(),
    }
    match owned(engine.local_state(|db| Ok(keep_of(&rows(db)?)))) {
        Ok(Some(keep)) => send(Answer::Keep(keep)),
        Ok(None) => nothing(),
        Err(_) => unreadable(),
    }
}

/// The figures of [`read_local`] alone, without the folder tree, which reads every row. Not readable: what is held stays.
pub(super) fn read_sizes<E: DriveEngine>(engine: &E, account: &str, send: &dyn Fn(Answer)) {
    if !still_for(engine, account) {
        return send(Answer::OnThisPc(None));
    }
    let system_copies = crate::engine_host::macos_downloaded::system()
        .and_then(|source| crate::engine_host::macos_downloaded::copies(engine, source).ok());
    match owned(engine.local_state(|db| on_this_pc(engine, db, system_copies.as_deref()))) {
        Ok(on_pc) => send(Answer::OnThisPc(on_pc)),
        Err(_) => log("drive settings: the local state could not be read"),
    }
}

/// Task 2488: a local state that is not this account's reads as nothing (`None`); so does one read across a lock or a
/// sign-out. Anything else that is not handed out could not be read.
fn owned<T>(read: Result<Result<T, String>, LocalStateRefused>) -> Result<Option<T>, String> {
    match read {
        Ok(read) => read.map(Some),
        Err(refused) if refused.not_this_accounts() || refused == LocalStateRefused::SessionChanged => Ok(None),
        Err(_) => Err("not handed out".to_string()),
    }
}

/// What this PC holds, and the settings beside it: sums the database works out, no list of the files.
fn on_this_pc<E: DriveEngine>(
    engine: &E,
    db: &StateDb,
    system_copies: Option<&[crate::engine_host::macos_downloaded::Item]>,
) -> Result<OnThisPc, String> {
    let (limit_bytes, status_on_files) = engine.local_settings()?;
    let downloaded = match system_copies {
        Some(copies) => crate::engine_host::macos_downloaded::bytes_of(copies),
        None => db.cache_bytes_by_effective_pin(false).map_err(|_| "cache")?,
    };
    let summary = db.kept_summary().map_err(|_| "kept")?;
    Ok(OnThisPc {
        downloaded,
        kept_items: summary.items as usize,
        kept_bytes: summary.bytes,
        limit_bytes,
        status_on_files,
        // The tray's own read of the history: its newest row is the last change.
        last_change: crate::engine_host::tray::local_of(db, chrono::Utc::now().timestamp(), false)
            .rows
            .iter()
            .map(|row| row.at)
            .max(),
        disk_free: engine.sync_disk_free(),
    })
}

/// The live entries a page may list (never a device's manifest in Backups).
pub(crate) fn live_entries(db: &StateDb) -> Result<Vec<FileEntry>, String> {
    Ok(rows(db)?.into_iter().map(|(entry, _)| entry).collect())
}

/// [`live_entries`], each with whether it is kept, from the same one read: no contract row is read.
pub(crate) fn rows(db: &StateDb) -> Result<Vec<(FileEntry, bool)>, String> {
    let backups = BackupsTree::read(db);
    Ok(model::live_rows_pinned(db)
        .map_err(|_| "rows")?
        .into_iter()
        .filter(|(entry, _)| !backups.is_hidden(&entry.path))
        .collect())
}

/// Storage insights: the account's use from Beebeeb, the rest from this PC's file list.
pub(crate) fn insights<E: DriveEngine>(engine: &E, account: &str) -> (Insights, Option<(i64, i64)>) {
    if !still_for(engine, account) {
        return (Insights::Failed(INSIGHTS_LOCKED.into()), None);
    }
    let usage = match engine.storage_info() {
        Ok(usage) => usage,
        Err(kind) => {
            let away = [AccountCallError::Offline, AccountCallError::Unavailable];
            let words = if away.iter().any(|away| kind == away.words()) {
                INSIGHTS_OFFLINE
            } else {
                INSIGHTS_FAILED
            };
            return (Insights::Failed(words.into()), None);
        }
    };
    // Task 2488: another account's local state reads as nothing for insights.
    let read = engine.local_state(|db| {
        let roots = model::backups_root_paths(db).map_err(|_| "roots")?;
        live_entries(db).map(|entries| {
            let files: Vec<&FileEntry> = entries.iter().filter(|e| !e.is_dir()).collect();
            insights_of(&files, &roots, usage)
        })
    });
    match read {
        Ok(Ok(insights)) => (insights, Some(usage)),
        // Not this account's state: show usage only, no breakdown.
        Err(refused) if refused.not_this_accounts() => (insights_of(&[], &[], usage), Some(usage)),
        Ok(Err(_)) | Err(_) => {
            log("drive settings: the file list could not be read for insights");
            (Insights::Failed(INSIGHTS_FAILED.into()), Some(usage))
        }
    }
}

/// What a file counts as on the page. The sidebar's split and this page share `model::storage_category`:
/// Backups, then photos and videos ("Media"), then the rest by its type.
pub(crate) fn kind_name(path: &str, backups: &[String]) -> &'static str {
    let name = path.rsplit('/').next().unwrap_or(path);
    match model::storage_category(path, name, backups) {
        model::StorageCategory::Backups => return "Backups",
        model::StorageCategory::Photos => return "Media",
        model::StorageCategory::Files => {}
    }
    let ext = path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "pdf" | "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "pages" | "xls" | "xlsx" | "xlsm" | "csv" | "ods"
        | "numbers" | "ppt" | "pptx" | "key" | "odp" | "epub" => "Documents",
        _ => "Other",
    }
}

/// The page for these files and this use. No files and nothing used: the empty state.
pub(crate) fn insights_of(files: &[&FileEntry], backups: &[String], (used, quota): (i64, i64)) -> Insights {
    if files.is_empty() && used == 0 {
        return Insights::Empty;
    }
    let mut kinds: Vec<(&'static str, i64, usize)> = Vec::new();
    for file in files {
        let name = kind_name(&file.path, backups);
        match kinds.iter_mut().find(|(k, _, _)| *k == name) {
            Some(kind) => {
                kind.1 += file.size_bytes.max(0);
                kind.2 += 1;
            }
            None => kinds.push((name, file.size_bytes.max(0), 1)),
        }
    }
    kinds.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let largest_kind = kinds.first().map_or(0, |k| k.1).max(1) as f32;
    let mut largest: Vec<&FileEntry> = files.to_vec();
    largest.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes).then(a.path.cmp(&b.path)));
    largest.truncate(LARGEST_TOP);
    let more = (largest.len() > LARGEST_SHOWN).then(|| {
        (
            format!("And {} more, down to ", largest.len() - LARGEST_SHOWN),
            size_words(largest.last().map_or(0, |f| f.size_bytes)),
        )
    });
    let total_bytes: i64 = files.iter().map(|f| f.size_bytes.max(0)).sum();
    let share = if quota > 0 {
        (used as f64 / quota as f64).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    Insights::Ready(Box::new(InsightsData {
        used: size_words(used),
        total: size_words(quota),
        plan: format!("{} plan", size_words(quota)),
        share,
        used_says: format!("{}% used", (share * 100.0).round() as u32),
        free_says: format!("{} free", size_words((quota - used).max(0))),
        totals: format!(
            "{} · {}",
            count_words(files.len(), "file", "files"),
            size_words(total_bytes)
        ),
        kinds: kinds
            .iter()
            .map(|(name, bytes, n)| KindShare {
                name: (*name).to_string(),
                says: format!("{} · {}", size_words(*bytes), count_words(*n, "file", "files")),
                share: *bytes as f32 / largest_kind,
            })
            .collect(),
        largest_says: format!("top {}", largest.len()),
        largest: largest
            .iter()
            .take(LARGEST_SHOWN)
            .map(|f| {
                let path = f.path.trim_matches('/').to_string();
                LargeFile {
                    id: f.file_id.clone(),
                    shown: cut_middle(&path),
                    kind: kind_name(&path, backups).to_string(),
                    size: size_words(f.size_bytes),
                    path,
                }
            })
            .collect(),
        more,
    }))
}

/// A path cut in the middle so the file name stays whole ("Backups/Anna's…ook Pro/Documents/Archive 2024.zip").
pub(crate) fn cut_middle(path: &str) -> String {
    let chars: Vec<char> = path.chars().collect();
    if chars.len() <= PATH_SHOWN {
        return path.to_string();
    }
    let name = path.rsplit('/').next().unwrap_or(path).chars().count();
    let head = 14.min(PATH_SHOWN.saturating_sub(name + 1));
    let tail = (PATH_SHOWN - head - 1).max(name);
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail.min(chars.len())..].iter().collect();
    format!("{start}\u{2026}{end}")
}

/// "240 GB", "3.1 GB", "940 MB": decimal units, one decimal where it says something.
pub(crate) fn size_words(bytes: i64) -> String {
    let bytes = bytes.max(0) as f64;
    let (value, unit) = [(1e12, "TB"), (1e9, "GB"), (1e6, "MB"), (1e3, "KB")]
        .into_iter()
        .find(|(size, _)| bytes >= *size)
        .map_or((bytes, "bytes"), |(size, unit)| (bytes / size, unit));
    if unit == "bytes" {
        return format!("{} bytes", value as u64);
    }
    let rounded = (value * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 || rounded >= 1000.0 {
        format!("{} {unit}", rounded.round() as u64)
    } else {
        format!("{rounded:.1} {unit}")
    }
}

/// The storage-limit rows' used figure: the limit counts in GiB (written "GB"), so used counts in the same unit.
/// "5 GB" for 5 GiB, "512 MB" for 512 MiB.
pub(crate) fn binary_words(bytes: i64) -> String {
    let bytes = bytes.max(0) as f64;
    const UNITS: [(f64, &str); 4] = [(1099511627776.0, "TB"), (1073741824.0, "GB"), (1048576.0, "MB"), (1024.0, "KB")];
    let (value, unit) = UNITS
        .into_iter()
        .find(|(size, _)| bytes >= *size)
        .map_or((bytes, "bytes"), |(size, unit)| (bytes / size, unit));
    if unit == "bytes" {
        return format!("{} bytes", value as u64);
    }
    let rounded = (value * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 || rounded >= 1000.0 {
        format!("{} {unit}", rounded.round() as u64)
    } else {
        format!("{rounded:.1} {unit}")
    }
}

/// "1 file", "3,140 files".
pub(crate) fn count_words(n: usize, one: &str, many: &str) -> String {
    let digits = n.to_string();
    let mut grouped = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(c);
    }
    format!("{grouped} {}", if n == 1 { one } else { many })
}

/// Keep on this PC's folder tree from the live rows: by path (a live row's place is its path), each folder with
/// what it holds, its size and whether it is kept. One pass over the rows, and one lookup per folder.
pub(crate) fn keep_of(rows: &[(FileEntry, bool)]) -> Keep {
    fn trim(path: &str) -> &str {
        path.trim_matches('/')
    }
    fn parent(path: &str) -> &str {
        path.rsplit_once('/').map_or("", |(head, _)| head)
    }
    /// What is directly in a place.
    #[derive(Default)]
    struct Inside<'a> {
        items: usize,
        bytes: i64,
        folders: Vec<(&'a FileEntry, bool)>,
    }
    let mut inside: HashMap<&str, Inside> = HashMap::new();
    let mut total: i64 = 0;
    for (entry, kept) in rows {
        let place = inside.entry(parent(trim(&entry.path))).or_default();
        place.items += 1;
        if entry.is_dir() {
            place.folders.push((entry, *kept));
        } else {
            let size = entry.size_bytes.max(0);
            place.bytes += size;
            total += size;
        }
    }
    // Each place's own bytes, counted for it and for every folder it is in.
    let mut bytes: HashMap<&str, i64> = HashMap::new();
    for (place, held) in &inside {
        let mut up = *place;
        while !up.is_empty() {
            *bytes.entry(up).or_default() += held.bytes;
            up = parent(up);
        }
    }
    fn level(at: &str, inside: &HashMap<&str, Inside>, bytes: &HashMap<&str, i64>) -> Vec<Folder> {
        let folders = inside.get(at).map_or(&[][..], |held| held.folders.as_slice());
        let mut out: Vec<Folder> = folders
            .iter()
            .map(|(entry, kept)| {
                let path = trim(&entry.path);
                // A folder without a path is in the top level under its label; nothing can be found below it.
                let (items, children) = if path.is_empty() {
                    (0, Vec::new())
                } else {
                    (inside.get(path).map_or(0, |held| held.items), level(path, inside, bytes))
                };
                Folder {
                    id: entry.file_id.clone(),
                    name: model::leaf_name(entry),
                    count: count_words(items, "item", "items"),
                    mb: bytes.get(path).copied().unwrap_or(0) as f32 / 1e6,
                    kept: *kept,
                    expandable: !children.is_empty(),
                    open: false,
                    children,
                }
            })
            .collect();
        out.sort_by_cached_key(|f| f.name.to_lowercase());
        out
    }
    Keep::Ready {
        folders: level("", &inside, &bytes),
        total_mb: total as f32 / 1e6,
    }
}

#[cfg(test)]
#[path = "drive_settings_reads_ids_tests.rs"]
mod ids_tests;

#[cfg(test)]
#[path = "drive_settings_storage_split_tests.rs"]
mod storage_split_tests;
