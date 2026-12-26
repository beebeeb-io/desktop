//! What accepted actions changed (`FilesSource::changes`), taken into the rows: a copy next to its original, a
//! folder that was made, and what this PC holds of an item once the engine said so.

use super::local::Late;
use super::source::{Action, ActionError, Change};
use crate::State;
use std::collections::HashMap;

impl State {
    /// Take what accepted actions changed (`FilesSource::changes`) into the rows: a copy stands
    /// next to its original, selected. Returns whether a copy arrived, and what failed after all.
    /// What a change of what this PC holds did is not in the answer: it is said at the next frame
    /// ([`State::late_changes`]), whoever drained it.
    pub fn take_changes(&mut self) -> (bool, Vec<(Action, ActionError)>) {
        let mut copies = Vec::new();
        let mut failures = Vec::new();
        for change in self.actions.source.changes() {
            match change {
                Change::Copied { after, item } => {
                    // A copy made in a folder that is no longer shown is there when it is shown again. One that the
                    // read after a check brought in already is selected, not shown twice (`reread.rs`).
                    if self.listing.items.iter().any(|i| i.id == item.id) {
                        copies.push(item.id.clone());
                    } else if let Some(at) = self.listing.items.iter().position(|i| i.id == after) {
                        copies.push(item.id.clone());
                        self.listing.items.insert(at + 1, *item);
                    }
                }
                Change::Made { item } => {
                    // A folder made in the folder shown stands in its rows, in the folder's order, once (the read after
                    // a check may have brought it in already: `reread.rs`).
                    if item.parent_id == self.listing.folder.id && !self.listing.items.iter().any(|i| i.id == item.id) {
                        self.listing.items.push((*item).clone());
                        self.apply_sort();
                    }
                    self.actions.made.push(*item);
                }
                // Dm-73: on a Mac an open another app did not take is said on the file's page.
                Change::Failed(super::source::Action::Open, why)
                    if cfg!(target_os = "macos") && crate::shell::viewer_intents::open_failed_later(self, why) => {}
                Change::Opened => crate::shell::viewer_intents::handed_over(),
                Change::Failed(super::source::Action::Upload, why) => {
                    // An upload that stopped after it was accepted: Try again sends what was not copied in.
                    // Always replaced, never kept: an older list from an earlier failure is not resent (a source that
                    // cannot say leaves none).
                    self.actions.retry_upload = self.actions.source.upload_retry_later();
                    failures.push((super::source::Action::Upload, why));
                }
                Change::Failed(action, why) => failures.push((action, why)),
                // A cancelled upload: its row leaves the folder now, and the message says where the copy is.
                Change::Cancelled { id } => {
                    // The rows under it move up: the selection, the current row and the anchor follow the FILES (by
                    // id), never the drawn positions (review of desktop#424).
                    let id_at = |s: &Self, row: usize| s.listing.items.get(row).map(|item| item.id.clone());
                    let current = self.selected.and_then(|row| id_at(self, row));
                    let anchor = self.actions.anchor.and_then(|row| id_at(self, row));
                    let selection: Vec<String> = self
                        .actions
                        .selection
                        .iter()
                        .filter_map(|&row| id_at(self, row))
                        .collect();
                    self.listing.items.retain(|item| item.id != id);
                    let row_of = |s: &Self, id: String| s.listing.items.iter().position(|item| item.id == id);
                    self.selected = current.and_then(|id| row_of(self, id));
                    self.actions.anchor = anchor.and_then(|id| row_of(self, id));
                    self.actions.selection = selection.into_iter().filter_map(|id| row_of(self, id)).collect();
                    self.set_toast(super::Toast::UploadCancelled);
                }
                Change::Queued => {
                    self.shell.reread_files();
                    // The rest of a long drop is asked for then.
                    self.actions.source.wake_after(super::source::QUEUED_AGAIN);
                }
                // A move to Trash or its Undo, answered later: drawn now, per item (`to_trash.rs`).
                Change::Trash { action, items } => self.trash_answered(action, items),
                // A link, answered later: held for this frame's `Tx`, which alone writes the clipboard (`link.rs`).
                Change::Link { action, answer } => self.actions.link.landed.push((action, answer)),
                Change::Local { action, items } => {
                    // The row reads what the engine says of the item now, changed or left: by id, never by
                    // position (the rows may have changed since it was asked), never from the action.
                    let now: HashMap<&str, _> =
                        items.iter().filter_map(|o| Some((o.id.as_str(), o.now.as_ref()?))).collect();
                    for row in &mut self.listing.items {
                        if let Some(now) = now.get(row.id.as_str()) {
                            row.pc_status = (*now).clone();
                        }
                    }
                    let left: Vec<&super::source::LocalOutcome> = items.iter().filter(|o| o.left.is_some()).collect();
                    // Where all were left, the reason that says most, whatever the order of the items (review of
                    // 2468, L256.2).
                    let late = match super::local::says_most(left.iter().filter_map(|o| o.left)) {
                        None => Late::Done(action),
                        Some(most) => Late::Left {
                            action,
                            why: if left.len() < items.len() {
                                ActionError::NotAll
                            } else {
                                most
                            },
                            ids: left.iter().map(|o| o.id.clone()).collect(),
                            // Try again is for what asking again can change: not a protected item, not a
                            // folder that holds something kept.
                            again: left
                                .iter()
                                .filter(|o| !matches!(o.left, Some(ActionError::Protected | ActionError::HoldsKept)))
                                .map(|o| o.id.clone())
                                .collect(),
                        },
                    };
                    self.actions.local.unsaid.push(late);
                }
            }
        }
        if !copies.is_empty() {
            self.select_ids(&copies);
        }
        (!copies.is_empty(), failures)
    }

    /// Every frame (`protected::poll`): for a source that answers later (`FilesSource::answers_later`), what
    /// the engine did to the copies on this PC is drawn now, per item, and said. Never before the engine did it.
    /// `true`: a row or a message changed, or something the source reads by itself came in (`FilesSource::arrived`).
    pub(super) fn late_changes(&mut self) -> bool {
        let mut changed = false;
        if self.actions.source.answers_later() {
            let waiting = self.actions.local.unsaid.len();
            let (copied, failures) = self.take_changes();
            changed = copied || self.actions.local.unsaid.len() > waiting;
            // Another action's late failure is said the same way; it names no items.
            for (action, why) in failures {
                self.actions.local.unsaid.push(Late::Left {
                    action,
                    why,
                    ids: Vec::new(),
                    again: Vec::new(),
                });
            }
            // After `changes`, which is where the source takes its answers in.
            changed |= self.actions.source.arrived();
        }
        self.say_late() || changed
    }
}

#[cfg(test)]
#[path = "local_tests.rs"]
mod tests;
