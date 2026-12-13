//! Collapsible hierarchical file tree builder with single-child empty directory compaction
//! (IntelliJ IDEA "Compact Middle Packages" / VS Code `compactFolders` style) for `AiReviewView`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use gitspace_review::ReviewFileItem;

/// Flattened visible row ready for virtualized/scrollable rendering in the review sidebar.
#[derive(Clone, Debug)]
pub enum FileTreeRow {
    Dir {
        /// Stable collapse key scoped to the section + full path inside the section.
        collapse_key: String,
        /// Full un-abbreviated compacted directory path relative to its parent node.
        full_segment: String,
        /// Display label (middle-abbreviated only when very deep & long; full path stays in tooltip).
        display_label: String,
        /// Full path from section root (for tooltip & opening directory on disk).
        full_rel_path: String,
        /// Resolved absolute path on disk when all descendant files share one worktree root.
        abs_dir_path: Option<PathBuf>,
        /// Nesting depth (0 = direct child of section header).
        depth: usize,
        /// Whether currently collapsed.
        collapsed: bool,
        /// Total changed files under this directory subtree.
        file_count: usize,
        /// Already reviewed files under this directory subtree.
        reviewed_count: usize,
        /// Aggregated insertions across subtree.
        insertions: usize,
        /// Aggregated deletions across subtree.
        deletions: usize,
        /// All descendant `(repo_id, rel_path)` keys for batch "mark directory reviewed".
        descendant_keys: Vec<(String, String)>,
    },
    File {
        /// Nesting depth (0 = file directly under section root).
        depth: usize,
        /// File basename (without parent directories).
        file_name: String,
        /// Underlying cross-repo review file item.
        item: ReviewFileItem,
    },
}

struct DirBuilder {
    name: String,
    subdirs: BTreeMap<String, DirBuilder>,
    files: Vec<ReviewFileItem>,
}

impl DirBuilder {
    fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            subdirs: BTreeMap::new(),
            files: Vec::new(),
        }
    }

    fn insert(&mut self, segments: &[&str], item: ReviewFileItem) {
        if segments.len() <= 1 {
            self.files.push(item);
            return;
        }
        let dir_name = segments[0];
        let child = self
            .subdirs
            .entry(dir_name.to_string())
            .or_insert_with(|| DirBuilder::new(dir_name));
        child.insert(&segments[1..], item);
    }
}

struct DirNode {
    segment: String,
    subdirs: Vec<DirNode>,
    files: Vec<ReviewFileItem>,
    file_count: usize,
    reviewed_count: usize,
    insertions: usize,
    deletions: usize,
}

impl DirBuilder {
    fn into_node(self, compact_empty_dirs: bool) -> DirNode {
        let mut subdirs: Vec<DirNode> = self
            .subdirs
            .into_values()
            .map(|child| child.into_node(compact_empty_dirs))
            .collect();
        subdirs.sort_by(|a, b| a.segment.to_lowercase().cmp(&b.segment.to_lowercase()));

        let mut files = self.files;
        files.sort_by(|a, b| {
            file_basename(&a.rel_path)
                .to_lowercase()
                .cmp(&file_basename(&b.rel_path).to_lowercase())
                .then_with(|| a.rel_path.cmp(&b.rel_path))
        });

        let mut segment = self.name;

        // Compact single-child empty directory chains (IDEA/VS Code `compactFolders`).
        // A non-root directory with 0 direct files and exactly 1 subdirectory merges with its child.
        if compact_empty_dirs && !segment.is_empty() {
            while files.is_empty() && subdirs.len() == 1 {
                let only_child = subdirs.remove(0);
                segment = format!("{segment}/{}", only_child.segment);
                subdirs = only_child.subdirs;
                files = only_child.files;
            }
        }

        let mut file_count = files.len();
        let mut reviewed_count = files.iter().filter(|f| f.reviewed).count();
        let mut insertions: usize = files.iter().map(|f| f.insertions).sum();
        let mut deletions: usize = files.iter().map(|f| f.deletions).sum();

        for sub in &subdirs {
            file_count += sub.file_count;
            reviewed_count += sub.reviewed_count;
            insertions += sub.insertions;
            deletions += sub.deletions;
        }

        DirNode {
            segment,
            subdirs,
            files,
            file_count,
            reviewed_count,
            insertions,
            deletions,
        }
    }
}

impl DirNode {
    fn collect_descendants(&self, out: &mut Vec<(String, String)>) {
        for sub in &self.subdirs {
            sub.collect_descendants(out);
        }
        for f in &self.files {
            out.push((f.repo_id.clone(), f.rel_path.clone()));
        }
    }

    fn common_worktree_root(&self) -> Option<&str> {
        let mut root: Option<&str> = None;
        for f in &self.files {
            match root {
                None => root = Some(f.worktree_path.as_str()),
                Some(r) if r == f.worktree_path.as_str() => {}
                Some(_) => return None,
            }
        }
        for sub in &self.subdirs {
            let sub_root = sub.common_worktree_root()?;
            match root {
                None => root = Some(sub_root),
                Some(r) if r == sub_root => {}
                Some(_) => return None,
            }
        }
        root
    }

    fn emit_rows(
        &self,
        section_key: &str,
        parent_rel: &str,
        depth: usize,
        strip_repo_prefix: bool,
        collapsed_dirs: &BTreeSet<String>,
        out: &mut Vec<FileTreeRow>,
    ) {
        for sub in &self.subdirs {
            let full_rel_path = if parent_rel.is_empty() {
                sub.segment.clone()
            } else {
                format!("{parent_rel}/{}", sub.segment)
            };
            let collapse_key = format!("{section_key}::{full_rel_path}");
            let collapsed = collapsed_dirs.contains(&collapse_key);

            let mut descendant_keys = Vec::with_capacity(sub.file_count);
            sub.collect_descendants(&mut descendant_keys);

            let abs_dir_path = sub.common_worktree_root().map(|wt| {
                let rel_on_disk = if strip_repo_prefix {
                    full_rel_path
                        .split_once('/')
                        .map(|(_, rest)| rest)
                        .unwrap_or("")
                } else {
                    full_rel_path.as_str()
                };
                if rel_on_disk.is_empty() {
                    PathBuf::from(wt)
                } else {
                    PathBuf::from(wt).join(rel_on_disk)
                }
            });

            out.push(FileTreeRow::Dir {
                collapse_key,
                display_label: format_compact_dir_label(&sub.segment),
                full_segment: sub.segment.clone(),
                full_rel_path: full_rel_path.clone(),
                abs_dir_path,
                depth,
                collapsed,
                file_count: sub.file_count,
                reviewed_count: sub.reviewed_count,
                insertions: sub.insertions,
                deletions: sub.deletions,
                descendant_keys,
            });

            if !collapsed {
                sub.emit_rows(
                    section_key,
                    &full_rel_path,
                    depth + 1,
                    strip_repo_prefix,
                    collapsed_dirs,
                    out,
                );
            }
        }

        for item in &self.files {
            out.push(FileTreeRow::File {
                depth,
                file_name: file_basename(&item.rel_path).to_string(),
                item: item.clone(),
            });
        }
    }

    fn collect_all_dir_keys(&self, section_key: &str, parent_rel: &str, out: &mut Vec<String>) {
        for sub in &self.subdirs {
            let full_rel_path = if parent_rel.is_empty() {
                sub.segment.clone()
            } else {
                format!("{parent_rel}/{}", sub.segment)
            };
            out.push(format!("{section_key}::{full_rel_path}"));
            sub.collect_all_dir_keys(section_key, &full_rel_path, out);
        }
    }
}

/// Build flattened tree rows for one section (a repo group, risk bucket, or flat-all section).
///
/// When `files` span multiple repositories inside the same section (e.g. inside a RiskBucket),
/// `repo_id` is automatically inserted as the top-level folder so paths from different repos
/// never collide.
pub fn build_section_tree_rows(
    section_key: &str,
    files: &[ReviewFileItem],
    compact_empty_dirs: bool,
    collapsed_dirs: &BTreeSet<String>,
) -> Vec<FileTreeRow> {
    let (root, has_multi_repo) = build_root_node(files, compact_empty_dirs);
    let mut rows = Vec::new();
    root.emit_rows(
        section_key,
        "",
        0,
        has_multi_repo,
        collapsed_dirs,
        &mut rows,
    );
    rows
}

/// Collect every collapsible directory key in a section (for "Collapse All Directories").
pub fn collect_section_dir_keys(
    section_key: &str,
    files: &[ReviewFileItem],
    compact_empty_dirs: bool,
) -> Vec<String> {
    let (root, _) = build_root_node(files, compact_empty_dirs);
    let mut keys = Vec::new();
    root.collect_all_dir_keys(section_key, "", &mut keys);
    keys
}

fn build_root_node(files: &[ReviewFileItem], compact_empty_dirs: bool) -> (DirNode, bool) {
    let unique_repos: BTreeSet<&str> = files.iter().map(|f| f.repo_id.as_str()).collect();
    let multi_repo = unique_repos.len() > 1;

    let mut builder = DirBuilder::new("");
    for item in files {
        let normalized = item.rel_path.replace('\\', "/");
        let mut segs: Vec<&str> = Vec::new();
        if multi_repo {
            segs.push(item.repo_id.as_str());
        }
        segs.extend(normalized.split('/').filter(|s| !s.is_empty()));
        if segs.is_empty() {
            segs.push(item.rel_path.as_str());
        }
        builder.insert(&segs, item.clone());
    }
    (builder.into_node(compact_empty_dirs), multi_repo)
}

pub fn file_basename(rel_path: &str) -> &str {
    rel_path
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(rel_path)
}

/// Keep compacted single-child folder labels legible in a ~290px sidebar.
///
/// Short paths (`<= 30` chars or `< 4` segments) render verbatim.
/// Deep boilerplate chains (e.g. Java `lamp-wms-biz/src/main/java/top/tangyh/lamp/wms`)
/// compact their middle segments to `lamp-wms-biz/…/lamp/wms` while preserving the full
/// exact path in the row tooltip.
pub fn format_compact_dir_label(segment: &str) -> String {
    if segment.chars().count() <= 30 {
        return segment.to_string();
    }
    let parts: Vec<&str> = segment.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 4 {
        return segment.to_string();
    }
    let first = parts[0];
    let tail_two = format!("{}/{}", parts[parts.len() - 2], parts[parts.len() - 1]);
    let candidate = format!("{first}/…/{tail_two}");
    if candidate.chars().count() < segment.chars().count() {
        candidate
    } else {
        segment.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitspace_review::ReviewBucket;

    fn mk_file(repo_id: &str, rel_path: &str, reviewed: bool, ins: usize, del: usize) -> ReviewFileItem {
        ReviewFileItem {
            repo_id: repo_id.to_string(),
            repo_name: repo_id.to_string(),
            worktree_path: format!("/tmp/wt/{repo_id}"),
            rel_path: rel_path.to_string(),
            status_code: "M".to_string(),
            staged: false,
            unstaged: true,
            insertions: ins,
            deletions: del,
            bucket: ReviewBucket::BusinessLogic,
            risk_reasons: Vec::new(),
            symbols: Vec::new(),
            diff_fingerprint: "fp".to_string(),
            reviewed,
            open_annotations: 0,
            unified_diff: String::new(),
        }
    }

    #[test]
    fn compacts_empty_java_package_chains() {
        let files = vec![
            mk_file("backend", "lamp-wms/lamp-wms-biz/src/main/java/top/tangyh/lamp/wms/service/A.java", true, 10, 2),
            mk_file("backend", "lamp-wms/lamp-wms-biz/src/main/java/top/tangyh/lamp/wms/job/B.java", false, 20, 0),
            mk_file("backend", "lamp-wms/lamp-wms-biz/pom.xml", false, 5, 1),
        ];

        let rows = build_section_tree_rows("backend", &files, true, &BTreeSet::new());
        let summary: Vec<(usize, String)> = rows
            .iter()
            .map(|r| match r {
                FileTreeRow::Dir { depth, full_segment, file_count, .. } => {
                    (*depth, format!("D:{full_segment}({file_count})"))
                }
                FileTreeRow::File { depth, file_name, .. } => (*depth, format!("F:{file_name}")),
            })
            .collect();

        assert_eq!(
            summary,
            vec![
                (0, "D:lamp-wms/lamp-wms-biz(3)".to_string()),
                (1, "D:src/main/java/top/tangyh/lamp/wms(2)".to_string()),
                (2, "D:job(1)".to_string()),
                (3, "F:B.java".to_string()),
                (2, "D:service(1)".to_string()),
                (3, "F:A.java".to_string()),
                (1, "F:pom.xml".to_string()),
            ]
        );
    }

    #[test]
    fn non_compact_preserves_every_intermediate_folder() {
        let files = vec![mk_file("backend", "a/b/c/Foo.java", false, 1, 0)];
        let rows = build_section_tree_rows("backend", &files, false, &BTreeSet::new());
        let dirs: Vec<String> = rows
            .iter()
            .filter_map(|r| match r {
                FileTreeRow::Dir { full_segment, .. } => Some(full_segment.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(dirs, vec!["a", "b", "c"]);
    }

    #[test]
    fn collapse_hides_subtree_and_keeps_dir_metrics() {
        let files = vec![
            mk_file("backend", "src/service/A.java", true, 12, 3),
            mk_file("backend", "src/service/B.java", false, 8, 1),
        ];
        let mut collapsed = BTreeSet::new();
        collapsed.insert("backend::src/service".to_string());

        let rows = build_section_tree_rows("backend", &files, true, &collapsed);
        assert_eq!(rows.len(), 1);
        match &rows[0] {
            FileTreeRow::Dir {
                full_segment,
                collapsed,
                file_count,
                reviewed_count,
                insertions,
                deletions,
                descendant_keys,
                ..
            } => {
                assert_eq!(full_segment, "src/service");
                assert!(*collapsed);
                assert_eq!(*file_count, 2);
                assert_eq!(*reviewed_count, 1);
                assert_eq!(*insertions, 20);
                assert_eq!(*deletions, 4);
                assert_eq!(descendant_keys.len(), 2);
            }
            _ => panic!("expected collapsed dir row"),
        }
    }

    #[test]
    fn abbreviates_long_compacted_labels_cleanly() {
        assert_eq!(format_compact_dir_label("lamp-base/lamp-base-biz"), "lamp-base/lamp-base-biz");
        assert_eq!(
            format_compact_dir_label("lamp-wms-biz/src/main/java/top/tangyh/lamp/wms"),
            "lamp-wms-biz/…/lamp/wms"
        );
    }
}
