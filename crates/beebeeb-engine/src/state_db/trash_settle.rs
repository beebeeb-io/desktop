//! 0.9.3: the rows of trashed items an older version left in a state the rules of this version do not expect.

use super::*;

impl StateDb {
    pub fn settle_trash_once(&self) -> Result<Option<usize>> {
        Ok(None)
    }
}
