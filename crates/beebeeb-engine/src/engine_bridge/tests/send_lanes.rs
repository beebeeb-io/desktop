//! drive-parallel-small-uploads: a queue step sends several changes at once. Each test names the rule it holds and
//! fails when that rule is broken.

use super::fixture_lanes::*;
use super::*;
use crate::engine_bridge::send_lanes::{SMALL_FILE_MAX, SMALL_LANES, SendQueue, Start};
use crate::test_api::Reply;
use std::time::Instant;

fn large() -> Vec<u8> {
    vec![7u8; SMALL_FILE_MAX as usize + 1]
}

/// The most of `whose` files that had an upload open at one moment: from the start of its `init` to its `complete`.
fn open_at_once(gate: &Gate, whose: impl Fn(&str) -> bool) -> usize {
    let mut edges: Vec<(Instant, i32)> = Vec::new();
    for seen in gate.seen() {
        if let Some(file) = seen.what.strip_prefix("init ").filter(|file| whose(file)) {
            edges.push((seen.began, 1));
            if let Some(end) = gate.first(&format!("complete {file}")).and_then(|done| done.ended) {
                edges.push((end, -1));
            }
        }
    }
    edges.sort();
    let (mut open, mut most) = (0, 0);
    for (_, step) in edges {
        open += step;
        most = most.max(open);
    }
    usize::try_from(most).unwrap()
}

/// Small files go up together, at most [`SMALL_LANES`] of them, and large ones one at a time beside them: what is held
/// in memory for uploads is bounded by the lanes, never by the queue.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn small_files_go_up_together_and_never_more_than_the_lanes() {
    let rig = Rig::start(|_| {}).await;
    rig.gate.answer_ms.store(30, Ordering::SeqCst);
    for n in 0..24 {
        rig.create(&id(n), None, b"small");
    }
    for n in 100..103 {
        rig.create(&id(n), None, &large());
    }
    let outcome = rig.step().await.unwrap().unwrap();
    assert_eq!(outcome.completed_op_ids.len(), 27, "{outcome:?}");
    let is_large = |file: &str| (100..103).any(|n| id(n) == file);
    assert_eq!(open_at_once(&rig.gate, |file| !is_large(file)), SMALL_LANES);
    assert_eq!(open_at_once(&rig.gate, is_large), 1, "one large file at a time");
}

/// With an upload limit one small file goes up beside a large one, and the next small one after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_a_limit_a_small_file_starts_beside_a_large_one() {
    let rig = Rig::start(|_| {}).await;
    rig.create(&id(100), None, &large());
    let small = rig.create(&id(1), None, b"small");
    rig.create(&id(2), None, b"small too");
    let db = rig.bridge.db();
    let due = db.list_due_operations(i64::MAX).unwrap();
    assert_eq!(due.len(), 3);
    let mut queue = SendQueue::new(true);
    queue.replace(db, due).unwrap();
    let next = |queue: &mut SendQueue| {
        queue
            .start_next(db, false, &mut |op| Ok(Start::Go(op.file_id.clone())))
            .unwrap()
            .flatten()
    };
    assert_eq!(next(&mut queue), Some(id(100)), "the large one");
    assert_eq!(next(&mut queue), Some(id(1)), "a small one beside it");
    assert_eq!(next(&mut queue), None, "one small upload at a time");
    queue.finished(&small);
    assert_eq!(next(&mut queue), Some(id(2)), "the large one is still going up");
}

/// Two large files, or a change whose file is busy, at the head of the queue hold back nothing but what is theirs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_that_cannot_start_does_not_hold_the_ones_behind_it() {
    let rig = Rig::start(|account| account.add_file_with_content(&id(50), None, "busy.txt", b"one")).await;
    let elsewhere = rig.bridge.begin_item(&id(50)).expect("nobody sends it yet");
    let busy = rig.save(&id(50), b"two");
    rig.gate.hold(&format!("init {}", id(100)));
    rig.create(&id(100), None, &large());
    rig.create(&id(101), None, &large());
    for n in 0..10 {
        rig.create(&id(n), None, b"small");
    }
    let step = rig.step();
    until("the small files are up", || rig.gate.count("complete ") == 10).await;
    assert_eq!(rig.gate.count(&format!("init {}", id(50))), 0, "its file is another step's");
    assert_eq!(rig.gate.count(&format!("init {}", id(101))), 0, "the large lane is taken");
    drop(elsewhere);
    rig.gate.release(&format!("init {}", id(100)));
    let outcome = step.await.unwrap().unwrap();
    assert!(outcome.completed_op_ids.contains(&busy), "{outcome:?}");
    assert_eq!(rig.gate.count("complete "), 13);
}

/// The order of the changes of one file: a save, a second save and a trash go one after the other, whatever lane is
/// free, and the second save only starts from the version the first one made.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_changes_of_one_file_keep_their_order_and_a_version_waits_for_its_base() {
    let file = id(1);
    let rig = Rig::start(|account| account.add_file_with_content(&id(1), None, "a.txt", b"one")).await;
    rig.gate.answer_ms.store(30, Ordering::SeqCst);
    rig.save(&file, b"two");
    rig.save(&file, b"three!");
    rig.trash(&file);
    let outcome = rig.step().await.unwrap().unwrap();
    assert_eq!(outcome.completed_op_ids.len(), 3, "{outcome:?}");
    let seen = rig.gate.seen();
    let at = |what: String| -> Vec<Seen> { seen.iter().filter(|s| s.what == what).cloned().collect() };
    let (inits, completes) = (at(format!("init {file}")), at(format!("complete {file}")));
    assert_eq!((inits.len(), completes.len()), (2, 2));
    assert!(completes[0].ended.unwrap() <= inits[1].began, "the second save began before the first was stored");
    assert!(
        completes[1].ended.unwrap() <= at(format!("trash {file}"))[0].began,
        "the trash passed a save"
    );
    assert_eq!(rig.account.item_state(&file).map(|(_, _, size)| size), Some(6), "the last save is the last");
}

/// A folder exists before what is in it, also for a folder in a new folder, while other files go on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_is_made_before_what_is_in_it() {
    let rig = Rig::start(|_| {}).await;
    let (outer, inner) = (id(10), id(11));
    rig.gate.hold(&format!("folder {outer}"));
    rig.create_folder(&outer, None);
    rig.create_folder(&inner, Some(&outer));
    rig.create(&id(1), Some(&inner), b"deep");
    rig.create(&id(2), Some(&outer), b"in it");
    rig.create(&id(3), None, b"beside it");
    let step = rig.step();
    until("the file beside the folder is up", || rig.gate.count(&format!("complete {}", id(3))) == 1).await;
    assert_eq!(rig.gate.count(&format!("folder {inner}")), 0);
    assert_eq!(rig.gate.count(&format!("init {}", id(1))) + rig.gate.count(&format!("init {}", id(2))), 0);
    rig.gate.release(&format!("folder {outer}"));
    let outcome = step.await.unwrap().unwrap();
    assert_eq!(outcome.completed_op_ids.len(), 5, "one step sends the whole new tree: {outcome:?}");
    let ended = |what: String| rig.gate.first(&what).unwrap().ended.unwrap();
    let began = |what: String| rig.gate.first(&what).unwrap().began;
    assert!(ended(format!("folder {outer}")) <= began(format!("folder {inner}")));
    assert!(ended(format!("folder {outer}")) <= began(format!("init {}", id(2))));
    assert!(ended(format!("folder {inner}")) <= began(format!("init {}", id(1))));
}

/// A folder's trash never passes a change in that folder: the file moved out of it is out first, and the file going up
/// into it is stored first. A folder that has nothing to do with them waits for neither.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folders_trash_waits_for_the_changes_in_it_and_for_no_other() {
    let (folder, sub, other) = (id(10), id(11), id(12));
    let rig = Rig::start(|account| {
        account.add_item(&id(10), None, "F", true, 0);
        account.add_item(&id(11), Some(&id(10)), "Sub", true, 0);
        account.add_item(&id(12), None, "Other", true, 0);
        account.add_file_with_content(&id(1), Some(&id(11)), "out.txt", b"moves out");
    })
    .await;
    rig.gate.hold(&format!("patch {}", id(1)));
    rig.gate.hold(&format!("init {}", id(2)));
    rig.move_out(&id(1), &sub);
    rig.create(&id(2), Some(&sub), &large());
    rig.trash(&folder);
    rig.trash(&other);
    rig.create(&id(3), None, b"after them");
    let step = rig.step();
    until("the file behind them is up", || rig.gate.count(&format!("complete {}", id(3))) == 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(rig.gate.count("trash "), 0, "two folder changes keep their order, and the first one waits");
    rig.gate.release(&format!("patch {}", id(1)));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(rig.gate.count("trash "), 0, "the upload into the folder is still open");
    rig.gate.release(&format!("init {}", id(2)));
    let outcome = step.await.unwrap().unwrap();
    assert_eq!(outcome.completed_op_ids.len(), 5, "{outcome:?}");
    let trashed = rig.gate.first(&format!("trash {folder}")).unwrap().began;
    assert!(rig.gate.first(&format!("patch {}", id(1))).unwrap().ended.unwrap() <= trashed);
    assert!(rig.gate.first(&format!("complete {}", id(2))).unwrap().ended.unwrap() <= trashed);
}

/// The other half: a file made in a folder after its trash and its restore were queued waits for both; a folder's
/// change waits only for what is in that folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_in_a_folder_waits_for_the_folders_own_change_before_it() {
    let (folder, other) = (id(10), id(12));
    let rig = Rig::start(|account| {
        account.add_item(&id(10), None, "F", true, 0);
        account.add_item(&id(12), None, "Other", true, 0);
    })
    .await;
    rig.gate.hold(&format!("patch {folder}"));
    rig.gate.hold(&format!("init {}", id(5)));
    rig.create(&id(5), Some(&other), &large());
    rig.queue(|op| {
        op.kind = OperationKind::MoveFile;
        op.file_id = Some(folder.clone());
        op.parent_id = Some(other.clone());
        op.metadata_json = Some(serde_json::json!({ "vacated_parent_id": null }).to_string());
    });
    rig.create(&id(1), Some(&folder), b"in it");
    rig.create(&id(2), None, b"beside it");
    let step = rig.step();
    until("the folder's move is asked, beside an upload that is not in it", || {
        rig.gate.count(&format!("patch {folder}")) == 1 && rig.gate.count(&format!("complete {}", id(2))) == 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.gate.count(&format!("init {}", id(1))), 0);
    rig.gate.release(&format!("patch {folder}"));
    rig.gate.release(&format!("init {}", id(5)));
    let outcome = step.await.unwrap().unwrap();
    assert_eq!(outcome.completed_op_ids.len(), 4, "{outcome:?}");
}

/// Nothing is reported as uploaded before the server confirmed it: while `complete` is not answered the change stays
/// queued and the file says it is uploading.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_is_uploaded_only_once_the_server_said_so() {
    let rig = Rig::start(|account| {
        for n in 0..3 {
            account.add_file_with_content(&id(n), None, &format!("{n}.txt"), b"one");
        }
    })
    .await;
    rig.gate.hold("complete ");
    let ops: Vec<String> = (0..3).map(|n| rig.save(&id(n), b"two")).collect();
    let step = rig.step();
    until("three completes are asked", || rig.gate.count("complete ") == 3).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    for (n, op) in ops.iter().enumerate() {
        assert!(rig.queued(op).is_some(), "it left the queue before the answer");
        assert_eq!(rig.status(&id(n as u32)), Some(FileStatus::Uploading));
    }
    assert!(!step.is_finished());
    rig.gate.release("complete ");
    let outcome = step.await.unwrap().unwrap();
    assert_eq!(outcome.completed_op_ids.len(), 3);
    assert!(ops.iter().all(|op| rig.queued(op).is_none()));
}

/// No change is sent twice: not by a second whole step, not by a save's own send beside the step.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_change_is_sent_twice_by_steps_that_run_together() {
    let rig = Rig::start(|account| {
        for n in 0..12 {
            account.add_file_with_content(&id(n), None, &format!("{n}.txt"), b"one");
        }
    })
    .await;
    rig.gate.answer_ms.store(20, Ordering::SeqCst);
    for n in 0..12 {
        rig.save(&id(n), b"two");
    }
    let mut steps: Vec<Step> = vec![rig.step(), rig.step()];
    let (bridge, root) = (rig.bridge.clone(), rig.root.clone());
    steps.push(tokio::spawn(async move { bridge.process_due_changes(&root, now_secs()).await }));
    for n in 0..12 {
        let (bridge, root) = (rig.bridge.clone(), rig.root.clone());
        steps.push(tokio::spawn(async move {
            bridge.process_due_file(&root, now_secs(), &id(n)).await
        }));
    }
    let mut completed = 0;
    for step in steps {
        completed += step.await.unwrap().unwrap().completed_op_ids.len();
    }
    assert_eq!(completed, 12, "each is recorded once");
    assert_eq!(rig.gate.count("init "), 12, "each is sent once");
}

/// A change that failed in another step since this step made its list is not sent again before its retry time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_that_failed_elsewhere_meanwhile_waits_out_its_backoff() {
    let rig = Rig::start(|_| {}).await;
    rig.gate.hold("init ");
    for n in 0..SMALL_LANES as u32 {
        rig.create(&id(n), None, b"small");
    }
    let last = rig.create(&id(90), None, b"failed elsewhere");
    let step = rig.step();
    until("every lane is taken", || rig.gate.count("init ") == SMALL_LANES).await;
    // Another step tried it meanwhile, and its server was not there.
    let ClaimOutcome::Claimed(claimed) = rig.db().claim_operation(&last, now_secs()).unwrap() else {
        panic!("it is due");
    };
    assert!(
        rig.db()
            .record_attempt_claimed(&last, &claimed.claim_id, 1, now_secs() + 600, Some("no answer"))
            .unwrap()
    );
    rig.gate.release("init ");
    let outcome = step.await.unwrap().unwrap();
    assert_eq!(outcome.completed_op_ids.len(), SMALL_LANES);
    assert_eq!(rig.gate.count(&format!("init {}", id(90))), 0, "sent again at once");
    assert_eq!(rig.queued(&last).unwrap().attempts, 1);
}

/// A pause of the account on a 429 holds for every sender: from the refusal to the end of the pause no lane, and no
/// save's own send, asks the server anything. And a burst of 429s gives up on nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pause_on_a_429_holds_every_lane_and_uses_up_no_change() {
    let rig = Rig::start(|account| account.add_file_with_content(&id(50), None, "s.txt", b"one")).await;
    let mut ops = Vec::new();
    for n in 0..20 {
        ops.push(rig.create(&id(n), None, b"small"));
    }
    // One attempt left for each: a counted failure would park it.
    rig.db()
        .hold_lock_for_test()
        .execute("UPDATE operation_queue SET attempts = 4", [])
        .unwrap();
    let refused_at = Arc::new(Mutex::new(None::<Instant>));
    let (at, mut left) = (refused_at.clone(), SMALL_LANES);
    rig.gate.refuse(move |what| {
        if left == 0 || !what.starts_with("init ") {
            return None;
        }
        left -= 1;
        // The pause begins at the first refusal; the others of the burst were asked before it. Only the first answer
        // waits, so that the gate takes the rest of the burst right after it and the pause begins with the burst's end.
        if at.lock().unwrap().is_none() {
            std::thread::sleep(Duration::from_millis(60));
            at.lock().unwrap().get_or_insert_with(Instant::now);
        }
        Some(Reply::error(429, "rate_limited"))
    });
    let step = rig.step();
    until("the account is refused", || refused_at.lock().unwrap().is_some()).await;
    ops.push(rig.save(&id(50), b"two"));
    let (bridge, root) = (rig.bridge.clone(), rig.root.clone());
    let own = tokio::spawn(async move { bridge.process_due_file(&root, now_secs(), &id(50)).await });
    step.await.unwrap().unwrap();
    own.await.unwrap().unwrap();
    let paused = refused_at.lock().unwrap().unwrap();
    // The burst's own refusals are handled one after another by this test's gate; what is asked after the last of them
    // must wait at least the pause's floor (400 ms).
    let burst_over = rig
        .gate
        .seen()
        .iter()
        .filter(|seen| seen.what.starts_with("init "))
        .take(SMALL_LANES)
        .filter_map(|seen| seen.ended)
        .max()
        .unwrap();
    let early: Vec<String> = rig
        .gate
        .seen()
        .iter()
        .filter(|seen| seen.began > paused + Duration::from_millis(100) && seen.began < burst_over + Duration::from_millis(250))
        .map(|seen| seen.what.clone())
        .collect();
    assert!(early.is_empty(), "asked during the pause: {early:?}");
    let given_up: Vec<&String> = ops
        .iter()
        .filter(|op| rig.queued(op).is_some_and(|op| op.attempts >= op.max_attempts))
        .collect();
    assert!(given_up.is_empty(), "a 429 used up {given_up:?}");
    assert_eq!(rig.gate.count("complete "), 21 - SMALL_LANES, "the others went on after the pause");
}

/// A stop ends every lane of a step at once, also with a server that answers nothing, and nothing keeps the client
/// (and in it the key) after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_ends_every_lane_and_leaves_no_key_behind() {
    let rig = Rig::start(|account| account.add_file_with_content(&id(50), None, "s.txt", b"one")).await;
    for held in ["init ", "chunk ", "complete "] {
        rig.gate.hold(held);
    }
    for n in 0..20 {
        rig.create(&id(n), None, b"small");
    }
    rig.create(&id(100), None, &large());
    rig.save(&id(50), b"two");
    let api = Arc::downgrade(&rig.bridge.api);
    let step = rig.step();
    // Six small files, a large one and a save.
    until("the lanes are full", || rig.gate.count("init ") == SMALL_LANES + 2).await;
    let stopped = Instant::now();
    rig.stop.store(true, Ordering::SeqCst);
    step.await.unwrap().unwrap();
    assert!(stopped.elapsed() < Duration::from_secs(2), "the step ended after {:?}", stopped.elapsed());
    assert_eq!(rig.gate.count("init "), SMALL_LANES + 2, "nothing was started after the stop");
    assert_eq!(api.strong_count(), 1, "only this test's bridge still holds the client and its key");
    assert!(rig.bridge.begin_item(&id(0)).is_some(), "the lanes gave back what they held");
}

/// A save by a person waits for no queue and no backup: queued without any nudge while every lane is taken by files
/// that do not move, it is sent at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_save_goes_past_a_long_queue_and_a_large_file() {
    let file = id(7000);
    let rig = Rig::start(|account| account.add_file_with_content(&id(7000), None, "s.txt", b"one")).await;
    // Nothing of the queue is ever answered: ids below 100 and from 1000.
    rig.gate.hold("init a0940000-0000-4000-8000-0000000000");
    rig.gate.hold("init a0940000-0000-4000-8000-000000001");
    for n in 10..50 {
        rig.create(&id(n), None, b"small");
    }
    rig.create(&id(1000), None, &large());
    rig.create(&id(1001), None, &large());
    let step = rig.step();
    until("the lanes are full", || rig.gate.count("init ") == SMALL_LANES + 1).await;
    let saved = Instant::now();
    let save = rig.save(&file, &large());
    until("the save is stored", || rig.queued(&save).is_none()).await;
    assert!(saved.elapsed() < Duration::from_secs(5), "the save took {:?}", saved.elapsed());
    // A second save of the same file, made while the step still runs, goes in the same step too.
    let second = rig.save(&file, b"three");
    until("the second save is stored", || rig.queued(&second).is_none()).await;
    assert!(!step.is_finished());
    rig.stop.store(true, Ordering::SeqCst);
    step.await.unwrap().unwrap();
}

/// Files added while a large one goes up do not wait for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn files_added_during_a_large_upload_go_up_beside_it() {
    let rig = Rig::start(|_| {}).await;
    rig.gate.hold(&format!("chunk {}", id(100)));
    rig.create(&id(100), None, &large());
    let step = rig.step();
    until("the large file is going up", || rig.gate.count(&format!("chunk {}", id(100))) > 0).await;
    let folder = id(10);
    rig.create_folder(&folder, None);
    rig.create(&id(1), Some(&folder), b"in the new folder");
    rig.create(&id(2), None, b"small");
    until("both files are up", || rig.gate.count("complete ") == 2).await;
    assert!(!step.is_finished());
    rig.gate.release(&format!("chunk {}", id(100)));
    assert_eq!(step.await.unwrap().unwrap().completed_op_ids.len(), 4);
}

/// The hold of one change (refused, paused, given up) does not stop the others, and is recorded on that change alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_a_paused_and_a_given_up_change_stop_no_other() {
    let rig = Rig::start(|_| {}).await;
    let forbidden = rig.create(&id(1), None, b"403");
    let failing = rig.create(&id(2), None, b"500");
    let last_try = rig.create(&id(3), None, b"400, its last attempt");
    rig.db()
        .hold_lock_for_test()
        .execute("UPDATE operation_queue SET attempts = 4 WHERE op_id = ?1", [&last_try])
        .unwrap();
    let ok: Vec<String> = (10..30).map(|n| rig.create(&id(n), None, b"fine")).collect();
    let (first, second, third) = (format!("init {}", id(1)), format!("init {}", id(2)), format!("init {}", id(3)));
    rig.gate.refuse(move |what| {
        if what == first {
            Some(Reply::error(403, "forbidden"))
        } else if what == second {
            Some(Reply::error(500, "broken"))
        } else if what == third {
            Some(Reply::error(400, "bad_request"))
        } else {
            None
        }
    });
    let outcome = rig.step().await.unwrap().unwrap();
    assert_eq!(outcome.completed_op_ids.len(), ok.len(), "{outcome:?}");
    assert_eq!(outcome.paused_op_ids, [forbidden]);
    let mut retried = outcome.retried_op_ids.clone();
    retried.sort();
    assert_eq!(retried, [failing.clone(), last_try.clone()]);
    assert_eq!(rig.queued(&failing).unwrap().attempts, 1);
    assert_eq!(rig.queued(&last_try).unwrap().attempts, 5);
}

/// A nudge while a step runs asks that step to look again: what was made due again meanwhile (Try again) is sent now.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_nudge_during_a_step_is_served_by_that_step() {
    let rig = Rig::start(|_| {}).await;
    rig.gate.hold(&format!("chunk {}", id(100)));
    rig.create(&id(100), None, &large());
    let later = rig.create(&id(1), None, b"try again");
    rig.db()
        .hold_lock_for_test()
        .execute("UPDATE operation_queue SET next_retry_at = ?2 WHERE op_id = ?1", rusqlite::params![later, now_secs() + 600])
        .unwrap();
    let step = rig.step();
    until("the large file is going up", || rig.gate.count(&format!("chunk {}", id(100))) > 0).await;
    rig.db()
        .hold_lock_for_test()
        .execute("UPDATE operation_queue SET next_retry_at = 0 WHERE op_id = ?1", [&later])
        .unwrap();
    let nudged = rig.bridge.process_due_changes(&rig.root, now_secs()).await.unwrap();
    assert!(nudged.completed_op_ids.is_empty(), "the running step's to send");
    until("it is sent", || rig.queued(&later).is_none()).await;
    assert!(!step.is_finished());
    rig.gate.release(&format!("chunk {}", id(100)));
    step.await.unwrap().unwrap();
}

mod backup {
    #![allow(dead_code)] // the backup fixture serves other tests too
    use super::super::*;
    use super::{Rig, SMALL_LANES, id, large, until};
    use crate::state_db::BackupEnqueue;

    include!("fixture_backup.rs");

    /// The backup's uploads stand behind every change and leave it a lane, and a change waits for no large backup.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_change_does_not_wait_behind_the_backup() {
        let rig = Rig::start(|_| {}).await;
        rig.db().set_owner(&identity(ALICE)).unwrap();
        for n in 0..12 {
            let bytes = if n == 0 { large() } else { format!("photo {n}").into_bytes() };
            enqueue(&rig.bridge, &person_file(rig.root.parent().unwrap(), &format!("{n}.txt"), &bytes));
        }
        rig.gate.hold("init ");
        let step = rig.step();
        until("the backup goes up", || rig.gate.count("init ") == SMALL_LANES).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(rig.gate.count("init "), SMALL_LANES, "five small ones and a large one: a lane stays free");
        rig.create(&id(1), None, b"small");
        rig.create(&id(2), None, &large());
        until("both changes began", || {
            rig.gate.count(&format!("init {}", id(1))) == 1 && rig.gate.count(&format!("init {}", id(2))) == 1
        })
        .await;
        rig.stop.store(true, Ordering::SeqCst);
        step.await.unwrap().unwrap();
    }
}
