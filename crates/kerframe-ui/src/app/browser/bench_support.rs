//! Browser-internal helpers for the explorer large-directory benchmark.

use std::path::Path;
use std::sync::Arc;

use super::directory::{self, DirSnapshot};
use super::{Browser, CardRef};

impl Browser {
    pub(in crate::app) fn benchmark_scan(&self, dir: &Path) -> Result<Arc<DirSnapshot>, String> {
        directory::list(dir, &self.generation, 0)
    }

    pub(in crate::app) fn benchmark_apply_scan(&mut self, dir: &Path, snapshot: Arc<DirSnapshot>) {
        self.apply_snapshot(dir.to_path_buf(), snapshot, false);
    }

    pub(in crate::app) fn benchmark_seed_visible_covers(&self) {
        let indices = self.explorer_indices();
        let snapshot = self.explorer_snapshot();
        let cards = self.cards_handle();
        for row in 0..24 {
            let Some(&index) = indices.get(row) else {
                break;
            };
            cards.seed_test_cover(&CardRef::File {
                path: snapshot.path(index as usize),
                visual: true,
            });
        }
    }
}
