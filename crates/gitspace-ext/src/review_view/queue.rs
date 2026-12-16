//! The sidebar, keyboard, and review actions follow the same visible tree.
use super::*;

/// Separate index and working-copy views of the same path share a file decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lane {
    Work,
    Index,
    Range,
}

impl Lane {
    /// Keep mixed files visible on both sides, with independent diff sources.
    pub(super) fn includes(self, f: &ReviewFileItem) -> bool {
        match self {
            Self::Work => f.unstaged || !f.staged,
            Self::Index => f.staged,
            Self::Range => true,
        }
    }

    /// A collapse action in one pane must not hide the other pane.
    pub(super) fn section(self, label: &str) -> String {
        format!("{self:?}/{label}")
    }

    /// Title for the fixed header of a scroll pane.
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Work => "未暂存",
            Self::Index => "已暂存",
            Self::Range => "对比变更",
        }
    }
}

/// One visible destination, including which version of a partially staged file to show.
pub(super) type Destination = (Lane, ReviewFileItem);

/// Search forward and wrap once, skipping the other copy of the same path.
pub(super) fn next_pending(rows: &[Destination], pos: usize) -> Option<Destination> {
    let (_, current) = rows.get(pos)?;
    rows[pos + 1..]
        .iter()
        .chain(&rows[..pos])
        .find(|(_, f)| {
            !f.reviewed && (current.repo_id != f.repo_id || current.rel_path != f.rel_path)
        })
        .cloned()
}

impl AiReviewView {
    /// Compare snapshots as a single range, never as index changes.
    pub(super) fn lanes(&self) -> &'static [Lane] {
        match (self.selected_turn_filter, self.scope) {
            (None, ReviewScope::WorkingTree) => &[Lane::Work, Lane::Index],
            (None, ReviewScope::StagedOnly) => &[Lane::Index],
            _ => &[Lane::Range],
        }
    }

    /// Reuse the renderer’s sort and collapse rules, including directory compaction.
    pub(super) fn visible_rows(&self, cx: &App) -> Vec<Destination> {
        let query = self.filter_input.read(cx).text().trim().to_lowercase();
        let mut rows = Vec::new();
        for &lane in self.lanes() {
            for (label, files) in self.grouped_sections(&query, lane) {
                let key = lane.section(&label);
                if self.collapsed_groups.contains(&key) {
                    continue;
                }
                if self.tree_view {
                    for row in build_section_tree_rows(
                        &key,
                        &files,
                        self.compact_empty_dirs,
                        &self.collapsed_dirs,
                    ) {
                        if let FileTreeRow::File { item, .. } = row {
                            rows.push((lane, item));
                        }
                    }
                } else {
                    rows.extend(files.into_iter().map(|f| (lane, f)));
                }
            }
        }
        rows
    }

    /// A path alone is ambiguous for partially staged files.
    pub(super) fn position(&self, rows: &[Destination]) -> Option<usize> {
        let (repo, path) = self.selected_key.as_ref()?;
        rows.iter().position(|(lane, f)| {
            *lane == self.selected_lane && &f.repo_id == repo && &f.rel_path == path
        })
    }

    /// Open the requested version, invalidating any older asynchronous response.
    pub(super) fn open_lane_file(
        &mut self,
        lane: Lane,
        file: &ReviewFileItem,
        cx: &mut Context<Self>,
    ) {
        self.selected_lane = lane;
        self.open_file(file, cx);
    }

    /// Preserve the original scroll handles and collapse sets throughout a search.
    pub(super) fn sync_filter(&mut self, cx: &mut Context<Self>) {
        let filtering =
            !self.filter_input.read(cx).text().trim().is_empty() || self.only_unreviewed;
        if filtering && self.tree_snapshot.is_none() {
            self.tree_snapshot = Some((
                std::mem::take(&mut self.collapsed_groups),
                std::mem::take(&mut self.collapsed_dirs),
                std::mem::take(&mut self.lane_scroll),
            ));
        } else if !filtering && let Some((groups, dirs, scroll)) = self.tree_snapshot.take() {
            self.collapsed_groups = groups;
            self.collapsed_dirs = dirs;
            self.lane_scroll = scroll;
        }
        if let Some(pane) = &self.diff_pane {
            pane.set_bar(self.build_diff_bar(cx), cx);
        }
        cx.notify();
    }

    /// Count a partial file once for review and in each applicable Git pane.
    pub(super) fn repo_files<'a>(
        &'a self,
        repo: &'a str,
    ) -> impl Iterator<Item = &'a ReviewFileItem> {
        self.bundle
            .iter()
            .flat_map(|b| &b.groups)
            .flat_map(|g| &g.files)
            .filter(move |f| f.repo_id == repo)
    }
}

/// Preserve the unfiltered tree while the filter has its own scrolling and expansion.
pub(super) type TreeSnapshot = (BTreeSet<String>, BTreeSet<String>, [ScrollHandle; 3]);

#[cfg(test)]
mod tests {
    use super::*;

    /// A partial file occurs twice but cannot be its own next destination.
    #[test]
    fn tree_order_and_partial_staging() {
        let file = |name: &str, staged: bool, reviewed: bool| ReviewFileItem {
            repo_id: "backend".into(),
            repo_name: "backend".into(),
            worktree_path: "/wt".into(),
            rel_path: name.into(),
            status_code: "M".into(),
            staged,
            unstaged: true,
            insertions: 1,
            deletions: 0,
            reviewed,
            bucket: ReviewBucket::BusinessLogic,
            risk_reasons: vec![],
            symbols: vec![],
            diff_fingerprint: "fp".into(),
            open_annotations: 0,
            unified_diff: String::new(),
        };
        let files = vec![
            file("A.java", false, false),
            file("src/Z.java", true, false),
            file("src/C.java", false, true),
        ];
        let work = Lane::Work.section("P3");
        assert_ne!(work, Lane::Index.section("P3"));
        let mut rows: Vec<_> = build_section_tree_rows(&work, &files, true, &BTreeSet::new())
            .into_iter()
            .filter_map(|row| match row {
                FileTreeRow::File { item, .. } => Some((Lane::Work, item)),
                _ => None,
            })
            .collect();
        assert_eq!(
            rows.iter()
                .map(|(_, f)| f.rel_path.as_str())
                .collect::<Vec<_>>(),
            ["src/C.java", "src/Z.java", "A.java"]
        );
        assert!(Lane::Index.includes(&files[1]) && Lane::Work.includes(&files[1]));
        assert!(!Lane::Index.includes(&files[0]));
        rows.push((Lane::Index, files[1].clone()));
        assert_eq!(next_pending(&rows, 1).unwrap().1.rel_path, "A.java");
        assert_eq!(next_pending(&rows, 3).unwrap().1.rel_path, "A.java");
        rows[2].1.reviewed = true;
        assert!(next_pending(&rows, 1).is_none());
    }
}
