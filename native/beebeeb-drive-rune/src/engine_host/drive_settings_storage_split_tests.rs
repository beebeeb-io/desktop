//! Insights' kinds and the sidebar's split are one definition (`model::storage_category`): Backups, photos and
//! videos, the rest. Invented names.

use super::*;
use crate::frames::settings::drive::Insights;
use beebeeb_engine::state_db::{FileEntry, FileStatus, ItemKind};

fn entry(id: &str, path: &str, size: i64) -> FileEntry {
    FileEntry {
        file_id: id.into(),
        path: path.into(),
        status: FileStatus::CloudOnly,
        size_bytes: size,
        modified_at: 1,
        content_hash: None,
        remote_updated_at: 1,
        parent_id: None,
        item_kind: ItemKind::File,
    }
}

#[test]
fn storage_insights_count_backups_photos_and_the_rest_like_the_sidebar() {
    let files = [
        entry("a", "Invented plan.pdf", 500),
        entry("b", "Invented song.mp3", 700),
        entry("c", "Trip/Invented shot.jpg", 30_000),
        entry("d", "Invented clip.mov", 200_000),
        entry("e", "Backups/Invented phone/Invented backed.jpg", 9_000_000),
    ];
    let refs: Vec<&FileEntry> = files.iter().collect();
    let roots = vec!["backups".to_string()];
    let Insights::Ready(data) = insights_of(&refs, &roots, (9_231_200, 10_000_000)) else { panic!("ready") };
    let says = |name: &str| data.kinds.iter().find(|k| k.name == name).map(|k| k.says.clone());
    assert_eq!(says("Backups").as_deref(), Some("9 MB · 1 file"), "backup bytes are not dropped");
    assert_eq!(says("Media").as_deref(), Some("230 KB · 2 files"), "photos and videos only");
    // Audio is a file now, as in the sidebar's split.
    assert_eq!(says("Other").as_deref(), Some("700 B · 1 file"));
    assert_eq!(data.totals, "5 files · 9.2 MB");
}

#[test]
fn the_limit_rows_used_figure_counts_in_the_limit_unit() {
    const GIB: i64 = 1024 * 1024 * 1024;
    // 5 GiB used under a 20 GiB limit: "5 GB of 20 GB", not "5.4 GB of 20".
    assert_eq!(format!("{} of {} GB", binary_words(5 * GIB), 20), "5 GB of 20 GB");
    // At the cap the used figure equals the limit, never above it.
    assert_eq!(binary_words(20 * GIB), "20 GB");
    assert_eq!(binary_words(512 * 1024 * 1024), "512 MB");
    assert_eq!(binary_words(0), "0 B");
}

/// Only the largest 50 are put in order: the same files in the same order as with every file sorted, equal sizes by path.
#[test]
fn the_largest_50_stand_as_in_a_full_sort() {
    // 200 files of 40 sizes, five of each, in no order of size or path.
    let files: Vec<FileEntry> = (0..200i64)
        .map(|n| {
            let n = n * 77 % 200;
            entry(&format!("f-{n}"), &format!("Invented {n:03}.bin"), n % 40 * 1_000)
        })
        .collect();
    let refs: Vec<&FileEntry> = files.iter().collect();
    let mut sorted = refs.clone();
    sorted.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes).then(a.path.cmp(&b.path)));
    let paths = |of: &[&FileEntry]| of.iter().map(|f| f.path.clone()).collect::<Vec<_>>();
    assert_eq!(paths(&largest_of(&refs)), paths(&sorted[..LARGEST_TOP]));
    // Fewer than that: all of them.
    assert_eq!(largest_of(&refs[..3]).len(), 3);
}
