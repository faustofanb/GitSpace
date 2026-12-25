//! 需求工作台。采用「规格 → 计划 → 执行 → 自动核验 → 人工验收」五层语义，
//! 编辑、预览、确认、轻编辑与恢复均限定在当前工作区内完成，切区不携带输入实体。

mod changes;
mod delivery;
mod header;
mod inspector;
mod kanban;
mod list;
mod rounds;
mod spec;
mod trees;
mod view;

use super::*;
use gitspace_application::{
    Registry,
    delivery::{ExternalSettleMode, ExternalSettlePreview},
    documents::{DocumentStore, Page, SaveError, save_document},
    trees::{
        RepoRecoveryInfo, RepoTreeHealth, TreePort, confirm_reattach_existing_branch,
        confirm_release_stale_binding, preview_reattach_existing_branch,
        preview_release_stale_binding,
    },
    work::{
        Action, Focus, Notebook, Proposal, ProposalSource, TaskInput, WorkPlan, WorkStore,
        confirm_work, confirm_work_with_approval,
        overview::{
            ArtifactsSummary, CicdLinkSummary, PlanDraftSummary, RequirementSummary, SummaryInput,
            WorktreeLiveStatus, build_requirement_summary, derive_delivery_signals,
        },
        prepare_work, prepare_work_with_approval, project_policy,
    },
};
use gitspace_domain::{
    CheckoutIdentity,
    delivery::SuggestedAction,
    documents::{
        Changes as DocChanges, GovernanceMode, Kind, ProjectApproval, RequirementCounts, StageKind,
        WorkBucket, WorkGroupBy, WorkItemMeta, WorkQuery, WorkQueueFilter, WorkViewMode, Workflow,
        WorktreeActivityFilter, classify_work_item, extract_requirement_from_worktree,
        matches_query, matches_requirement_id, requirement_state_label,
    },
};
use gitspace_workspace::{
    HandoffDigest, LocalVault, RequirementArtifacts, Shelf, VaultPlan, VaultStatus,
};
use gpui_kit::component::{
    input::{InputEvent, InputState, TextareaState},
    resizable::{ResizableState, h_resizable, resizable_panel},
};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

/// 中栏五层工作面页签。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum WorkTab {
    /// L1/L2：规格、AI 计划草案与多仓工作树实况矩阵。
    #[default]
    Spec,
    /// L3：受管工作树准备与变更审阅。
    Execution,
    /// L4/L5（左/右分栏）：证据中心（自动核验 vs 人工验收）。
    Evidence,
    /// L5：双轨提交、多目标矩阵与安全清理。
    Delivery,
    /// 轮次时间轴与同区需求关联。
    Rounds,
}

impl WorkTab {
    /// 按界面顺序返回全部页签。
    pub(super) const ALL: [Self; 5] = [
        Self::Spec,
        Self::Execution,
        Self::Evidence,
        Self::Delivery,
        Self::Rounds,
    ];

    /// 页签中文标签。
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Spec => "规格与工作树",
            Self::Execution => "变更审阅",
            Self::Evidence => "证据中心",
            Self::Delivery => "交付与清理",
            Self::Rounds => "轮次与关联",
        }
    }

    /// 由五层进度条阶段映射目标页签。
    pub(super) fn from_stage(stage: StageKind) -> Self {
        match stage {
            StageKind::Spec | StageKind::Plan => Self::Spec,
            StageKind::Execution => Self::Execution,
            StageKind::Verification => Self::Evidence,
            StageKind::Acceptance => Self::Delivery,
        }
    }
}

/// 规格区域内三层产物阅读与轻编辑子页签。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SpecDocTab {
    /// 主需求文档（`需求.md`）。
    #[default]
    Primary,
    /// 滚动交接摘要（`handoff.md`，硬上限 120 行）。
    Handoff,
    /// 只追加原始需求（`原始需求.md`）与图片附件（`assets/`）。
    OriginalAndAssets,
    /// 编号会话子文档与脚本。
    SessionDocs,
}

impl SpecDocTab {
    /// 子页签中文标签。
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Primary => "需求正文",
            Self::Handoff => "Handoff 摘要",
            Self::OriginalAndAssets => "原始需求与附件",
            Self::SessionDocs => "会话子文档",
        }
    }
}

/// 需求业务版本内联记录表单（新增/修改/取消/否决方案，不覆写 `原始需求.md`）。
pub(super) struct SpecVersionInlineForm {
    pub(super) req_id: String,
    pub(super) summary: Entity<InputState>,
    pub(super) reason: Entity<InputState>,
    pub(super) item_summary: Entity<InputState>,
    pub(super) item_kind: gitspace_domain::spec_versions::ChangeKind,
}

/// 需求页内轻量编辑态（完整 YAML 编辑/图谱/多标签仍保留在「文档」视图）。
pub(super) enum InlineBodyEditor {
    /// 编辑 `需求.md` 正文（经 `save_document` 条件保存）。
    PrimaryBody {
        page: Arc<Page>,
        editor: Entity<TextareaState>,
    },
    /// 编辑五段紧凑 `handoff.md` 表单（经 `compact_requirement_handoff_checked` 冲突保护写入）。
    HandoffForm {
        req_id: String,
        expected_before: Option<String>,
        goal: Entity<InputState>,
        completed: Entity<TextareaState>,
        decisions: Entity<TextareaState>,
        blockers: Entity<TextareaState>,
        next_actions: Entity<TextareaState>,
        evidence_refs: Entity<TextareaState>,
    },
}

/// 活跃工作树与需求关联项（指向真实 Git 检出身份，不依赖先建档）。
#[derive(Clone, Debug)]
pub(super) struct WorktreeLink {
    /// 主检出相对路径（如 `backend`）。
    pub(super) repo: String,
    /// 当前分支名或游离提交标签。
    pub(super) branch: String,
    /// 工作树磁盘绝对路径。
    pub(super) path: PathBuf,
    /// 解析后的真实工作树检出身份。
    pub(super) checkout: CheckoutIdentity,
}

/// 从本地活跃工作树聚合出的需求条目（可已建档或尚未建档）。
#[derive(Clone, Debug)]
pub(super) struct DiscoveredReq {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) worktrees: Vec<WorktreeLink>,
}

/// 从工作树分支名或目录路径中提取通用需求编号与可读标题（复用领域层统一实现）。
pub(super) fn extract_req_from_worktree(branch: &str, path: &Path) -> Option<(String, String)> {
    extract_requirement_from_worktree(branch, path)
}

/// 提取需求路径或编号中的 4 位年份（复用工作区层统一实现）。
pub(super) fn extract_req_year(path: Option<&Path>, id: &str) -> Option<String> {
    LocalVault::extract_req_year(path, id)
}

/// 解析 `handoff.md` 中指定段落的内容（兼容 `## 1. 目标`～`## 5. 下一步` 与无编号标题）。
pub(super) fn parse_handoff_section(content: &str, title: &str) -> String {
    let mut inside = false;
    let mut lines = Vec::new();
    for line in content.lines() {
        let t = line.trim();
        if let Some(raw_heading) = t.strip_prefix("## ") {
            let trimmed = raw_heading.trim();
            let after_digits = trimmed.trim_start_matches(|c: char| c.is_ascii_digit());
            let normalized = if after_digits.len() < trimmed.len() {
                after_digits
                    .strip_prefix('.')
                    .or_else(|| after_digits.strip_prefix('、'))
                    .map(str::trim_start)
                    .unwrap_or(trimmed)
            } else {
                trimmed
            };
            if normalized.starts_with(title) {
                inside = true;
                continue;
            } else if inside {
                break;
            }
        }
        if inside && !t.is_empty() {
            let clean = t.strip_prefix("- ").unwrap_or(t);
            if clean != "（暂无）" && clean != "（待补充）" {
                lines.push(clean.to_owned());
            }
        }
    }
    lines.join("\n")
}

/// 扫描当前工作区全部已登记仓库的活跃关联工作树，按需求编号聚合（只读、零副作用）。
pub(super) fn scan_worktree_reqs(
    db: &LocalRegistry,
    catalog: &gitspace_application::Catalog,
    profile: &gitspace_application::Registration,
) -> BTreeMap<String, DiscoveredReq> {
    scan_worktree_reqs_and_templates(db, catalog, profile).0
}

/// 单次遍历同时聚合需求关联工作树、实况状态与本地模板开发环境工作树（`.templates`）。
pub(super) fn scan_worktree_reqs_and_templates(
    db: &LocalRegistry,
    catalog: &gitspace_application::Catalog,
    profile: &gitspace_application::Registration,
) -> (BTreeMap<String, DiscoveredReq>, Vec<WorktreeLink>) {
    scan_worktrees_full(db, catalog, profile).0
}

/// 只读工作树扫描结果：需求聚合映射、模板工作树与全量实况状态。
type WorktreeScanResult = (
    (BTreeMap<String, DiscoveredReq>, Vec<WorktreeLink>),
    Vec<WorktreeLiveStatus>,
);

/// 完整只读扫描：按仓库有界并行（≤3 线程，匹配 16GB 预算），同时返回聚合需求工作树、模板工作树与全量实况状态列表。
fn scan_worktrees_full(
    db: &LocalRegistry,
    catalog: &gitspace_application::Catalog,
    profile: &gitspace_application::Registration,
) -> WorktreeScanResult {
    let mut map: BTreeMap<String, DiscoveredReq> = BTreeMap::new();
    let mut templates: Vec<WorktreeLink> = Vec::new();
    let mut live_all: Vec<WorktreeLiveStatus> = Vec::new();

    type RepoScanTuple = (
        Vec<WorktreeLink>,
        Vec<WorktreeLiveStatus>,
        Vec<(String, String, WorktreeLink)>,
    );
    let scan_one = |primary: &CheckoutIdentity| -> RepoScanTuple {
        let port = LocalWorkspace::new(db.clone(), catalog.clone());
        let repo_rel = primary.relative_path.display().to_string();
        let mut r_templates = Vec::new();
        let mut r_live = Vec::new();
        let mut r_discovered = Vec::new();
        let Ok(options) = port.repo_checkout_options(primary) else {
            return (r_templates, r_live, r_discovered);
        };
        let primary_branch = options
            .iter()
            .find(|o| o.is_primary)
            .map(|o| o.branch.as_str());
        let journal = port.journal(primary).unwrap_or_default();
        for opt in &options {
            if opt.is_primary {
                continue;
            }
            if crate::preview::git::commands::is_template_worktree_path(&opt.path) {
                if let Ok(checkout) = port.resolve_worktree(primary, &opt.path) {
                    r_templates.push(WorktreeLink {
                        repo: repo_rel.clone(),
                        branch: opt.branch.clone(),
                        path: opt.path.clone(),
                        checkout,
                    });
                }
                continue;
            }
            let live = port.inspect_worktree_live_status_with_branch(
                primary,
                opt,
                &journal,
                primary_branch,
            );
            let owner_id = live.owner_req_id.clone();
            r_live.push(live);
            let Some((id, title)) = owner_id
                .map(|oid| (oid.clone(), oid))
                .or_else(|| extract_req_from_worktree(&opt.branch, &opt.path))
            else {
                continue;
            };
            let Ok(checkout) = port.resolve_worktree(primary, &opt.path) else {
                continue;
            };
            r_discovered.push((
                id,
                title,
                WorktreeLink {
                    repo: repo_rel.clone(),
                    branch: opt.branch.clone(),
                    path: opt.path.clone(),
                    checkout,
                },
            ));
        }
        (r_templates, r_live, r_discovered)
    };

    let per_repo: Vec<_> = if profile.repositories.len() <= 1 {
        profile.repositories.iter().map(scan_one).collect()
    } else {
        let mut results = Vec::with_capacity(profile.repositories.len());
        for chunk in profile.repositories.chunks(3) {
            let chunk_res = std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|primary| scope.spawn(move || scan_one(primary)))
                    .collect();
                handles
                    .into_iter()
                    .filter_map(|h| h.join().ok())
                    .collect::<Vec<_>>()
            });
            results.extend(chunk_res);
        }
        results
    };

    for (r_templates, r_live, r_discovered) in per_repo {
        for t in r_templates {
            if !templates.iter().any(|w| w.path == t.path) {
                templates.push(t);
            }
        }
        live_all.extend(r_live);
        for (id, title, link) in r_discovered {
            let entry = map.entry(id.clone()).or_insert_with(|| DiscoveredReq {
                id,
                title,
                worktrees: Vec::new(),
            });
            if !entry.worktrees.iter().any(|w| w.path == link.path) {
                entry.worktrees.push(link);
            }
        }
    }
    templates.sort_by(|a, b| a.repo.cmp(&b.repo).then_with(|| a.path.cmp(&b.path)));
    ((map, templates), live_all)
}

/// 后台快照，不含其他区的任务、搜索词或凭据。所有产物与实况均在后台线程预取，渲染层零 I/O。
pub(super) struct Snapshot {
    vault: LocalVault,
    shelf: Arc<Shelf>,
    approved: BTreeSet<String>,
    book: Notebook,
    worktree_reqs: BTreeMap<String, DiscoveredReq>,
    template_worktrees: Vec<WorktreeLink>,
    worktrees_scanned: bool,
    live_worktrees: Vec<WorktreeLiveStatus>,
    summaries: BTreeMap<String, RequirementSummary>,
    handoff_cache: BTreeMap<String, Option<String>>,
    original_cache: BTreeMap<String, Option<String>>,
    artifacts_cache: BTreeMap<String, RequirementArtifacts>,
    spec_versions_cache: BTreeMap<String, gitspace_domain::spec_versions::SpecVersionLedger>,
    handoff_state_cache: BTreeMap<String, gitspace_application::handoff::HandoffState>,
    handoff_staleness_cache: BTreeMap<String, gitspace_application::handoff::HandoffStaleness>,
    checkpoints_cache: BTreeMap<String, Vec<gitspace_domain::checkpoints::CheckpointEntry>>,
    recovery_cache: BTreeMap<String, Vec<RepoRecoveryInfo>>,
    require_manual_approval: bool,
    approval_policy_source: String,
}

/// 首页只读取已绑定的主记录。通过独立凭据核实已声明状态，无需访问 Git。
pub(super) fn load(vault: LocalVault, new: bool) -> io::Result<Outcome> {
    let mut data = snapshot_cancellable(vault, None, &gitspace_workspace::CancelToken::new())?;
    populate_summaries_and_caches(&mut data, None);
    Ok(Response::Loaded(data, new).outcome())
}

/// 读取需求主记录并同步聚合各仓库活跃关联工作树、实况状态、CI/CD 关联与三层产物缓存。
fn load_with_worktrees(
    vault: LocalVault,
    new: bool,
    db: &LocalRegistry,
    catalog: &gitspace_application::Catalog,
    profile: &gitspace_application::Registration,
    prev_shelf: Option<&gitspace_workspace::Shelf>,
    cancel: &gitspace_workspace::CancelToken,
) -> io::Result<Outcome> {
    let mut data = snapshot_cancellable(vault, prev_shelf, cancel)?;
    let (manual, src) = match db.effective_manual_project_approval(profile.workspace.key) {
        Ok(pair) => pair,
        Err(e) => (true, format!("策略异常（已保护）：{e}")),
    };
    data.require_manual_approval = manual;
    data.approval_policy_source = src;
    let ((reqs, templates), live_all) = scan_worktrees_full(db, catalog, profile);
    data.worktree_reqs = reqs;
    data.template_worktrees = templates;
    data.live_worktrees = live_all;
    data.worktrees_scanned = true;
    populate_summaries_and_caches(&mut data, Some(db));
    Ok(Response::Loaded(data, new).outcome())
}

/// 流转后同一窗口重新核准主记录与立项凭据，再恢复需求选择。
fn snapshot(vault: LocalVault) -> io::Result<Snapshot> {
    snapshot_cancellable(vault, None, &gitspace_workspace::CancelToken::new())
}

/// 可取消且可复用已有 `Shelf` 的需求快照构建。
fn snapshot_cancellable(
    vault: LocalVault,
    prev_shelf: Option<&gitspace_workspace::Shelf>,
    cancel: &gitspace_workspace::CancelToken,
) -> io::Result<Snapshot> {
    let book = vault.notebook()?;
    let shelf = Arc::new(vault.refresh_cancellable(prev_shelf, false, cancel)?);
    let mut approved = BTreeSet::new();
    for (id, page) in &shelf.library.pages {
        if page.document.project.is_some() && vault.approved(page)? {
            approved.insert(id.clone());
        }
    }
    Ok(Snapshot {
        vault,
        shelf,
        approved,
        book,
        worktree_reqs: BTreeMap::new(),
        template_worktrees: Vec::new(),
        worktrees_scanned: false,
        live_worktrees: Vec::new(),
        summaries: BTreeMap::new(),
        handoff_cache: BTreeMap::new(),
        original_cache: BTreeMap::new(),
        artifacts_cache: BTreeMap::new(),
        spec_versions_cache: BTreeMap::new(),
        handoff_state_cache: BTreeMap::new(),
        handoff_staleness_cache: BTreeMap::new(),
        checkpoints_cache: BTreeMap::new(),
        recovery_cache: BTreeMap::new(),
        require_manual_approval: false,
        approval_policy_source: "默认".into(),
    })
}

/// 读取 `原始需求.md` 的有界预览（最多 64 KiB）与完整文件（上限 4 MiB）摘要；拒绝符号链接与非普通文件。
fn read_original_capped_with_digest(req_dir: &Path) -> Option<(Option<String>, String)> {
    use std::io::Read;
    let path = req_dir.join("原始需求.md");
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let file = std::fs::File::open(&path).ok()?;
    let mut bytes = Vec::new();
    file.take(4 * 1024 * 1024).read_to_end(&mut bytes).ok()?;
    let digest = gitspace_application::sha256_hex(&bytes);
    let slice = &bytes[..bytes.len().min(64 * 1024)];
    let text = String::from_utf8_lossy(slice).into_owned();
    let preview = (!text.trim().is_empty()).then_some(text);
    Some((preview, digest))
}

/// 后台预聚合的三层产物缓存集合（供异步摘要刷新回填 `Board`）。
struct PopulatedCaches {
    summaries: BTreeMap<String, RequirementSummary>,
    handoff_cache: BTreeMap<String, Option<String>>,
    original_cache: BTreeMap<String, Option<String>>,
    artifacts_cache: BTreeMap<String, RequirementArtifacts>,
    spec_versions_cache: BTreeMap<String, gitspace_domain::spec_versions::SpecVersionLedger>,
    handoff_state_cache: BTreeMap<String, gitspace_application::handoff::HandoffState>,
    handoff_staleness_cache: BTreeMap<String, gitspace_application::handoff::HandoffStaleness>,
    checkpoints_cache: BTreeMap<String, Vec<gitspace_domain::checkpoints::CheckpointEntry>>,
    recovery_cache: BTreeMap<String, Vec<RepoRecoveryInfo>>,
}

/// 统一在后台线程预取三层产物缓存与 `RequirementSummary`。
fn populate_summaries_and_caches(data: &mut Snapshot, db: Option<&LocalRegistry>) {
    let ws_key = data.book.workspace;
    let drafts_by_id: BTreeMap<String, &Proposal> = data
        .book
        .drafts
        .values()
        .filter(|d| d.action == Action::Adopt)
        .map(|d| (d.id.clone(), d))
        .collect();

    let mut summaries = BTreeMap::new();
    let mut handoff_cache = BTreeMap::new();
    let mut original_cache = BTreeMap::new();
    let mut artifacts_cache = BTreeMap::new();
    let mut spec_versions_cache = BTreeMap::new();
    let mut handoff_state_cache = BTreeMap::new();
    let mut handoff_staleness_cache = BTreeMap::new();
    let mut checkpoints_cache: BTreeMap<
        String,
        Vec<gitspace_domain::checkpoints::CheckpointEntry>,
    > = BTreeMap::new();
    let mut recovery_cache: BTreeMap<String, Vec<RepoRecoveryInfo>> = BTreeMap::new();
    let recovery_port = db.and_then(|reg| {
        reg.load()
            .ok()
            .map(|cat| LocalWorkspace::new(reg.clone(), cat))
    });
    let mut seen_ids = BTreeSet::new();

    if let Some(reg) = db
        && let Ok(cp_ledger) = reg.load_checkpoint_ledger(ws_key)
    {
        for entry in cp_ledger.entries {
            checkpoints_cache
                .entry(entry.req_id.clone())
                .or_default()
                .push(entry);
        }
    }
    let all_cicd_runs = db
        .and_then(|reg| reg.load_cicd_runs(ws_key).ok())
        .unwrap_or_default();
    let mut wt_probe_cache = std::collections::HashMap::new();
    // 预采集主仓分支一次，供全部活跃需求恢复诊断复用，避免每个需求×每仓重复执行 gitspace_git::inspect。
    let primary_branches: BTreeMap<String, Option<String>> = recovery_port
        .as_ref()
        .map(|port| port.collect_primary_branches(ws_key))
        .unwrap_or_default();

    let validation_policy = db
        .map(|reg| gitspace_workspace::validation_policy_for_workspace(reg, ws_key))
        .unwrap_or_else(|| "both".into());
    for (id, page) in &data.shelf.library.pages {
        let doc = &page.document;
        if doc.kind != Kind::Requirement {
            continue;
        }
        seen_ids.insert(id.clone());
        let st = doc.state.as_deref().unwrap_or("new");
        let is_managed = doc.project.is_some();
        let is_investigation = doc
            .project
            .as_ref()
            .is_some_and(|p| p.workflow == Workflow::Investigation);
        let has_closure = doc.project.as_ref().is_some_and(|p| p.closure.is_some());
        let approved = data.approved.contains(id);
        let assigned_repos: Vec<String> = doc
            .project
            .as_ref()
            .map(|p| p.repositories.iter().map(|r| r.repo.clone()).collect())
            .unwrap_or_default();
        let finished_repos: BTreeSet<String> = doc
            .project
            .as_ref()
            .and_then(|p| p.delivery.as_ref())
            .map(|d| {
                d.repos
                    .iter()
                    .filter(|(_, l)| l.finish.is_some())
                    .map(|(r, _)| r.clone())
                    .collect()
            })
            .unwrap_or_default();
        let mut linked_wts: Vec<WorktreeLiveStatus> = data
            .live_worktrees
            .iter()
            .filter(|wt| {
                wt.owner_req_id.as_deref() == Some(id.as_str())
                    || matches_requirement_id(id, &wt.branch, Path::new(&wt.path))
            })
            .cloned()
            .collect();
        for wt in &mut linked_wts {
            if finished_repos.contains(&wt.repo) {
                wt.has_finish = true;
            }
        }
        let managed_ready_repos = assigned_repos
            .iter()
            .filter(|repo| {
                finished_repos.contains(*repo)
                    || linked_wts.iter().any(|w| &w.repo == *repo && w.is_managed)
            })
            .count();

        if is_managed
            && !is_investigation
            && st != "done"
            && let Some(port) = recovery_port.as_ref()
        {
            let info = port.inspect_requirement_recovery_fast(
                page,
                &data.shelf.library,
                &data.vault,
                &primary_branches,
            );
            if !info.is_empty() {
                recovery_cache.insert(id.clone(), info);
            }
        }

        let is_done = st == "done";
        let req_dir_rel = page.path.parent();
        let artifacts_raw = if let Some(dir_rel) = req_dir_rel {
            data.vault
                .inspect_requirement_dir_artifacts_at(id, dir_rel)
                .ok()
        } else {
            data.vault.inspect_requirement_artifacts(id).ok()
        };
        let artifacts_summary = artifacts_raw
            .as_ref()
            .map(|a| ArtifactsSummary {
                has_original: a.has_original,
                has_handoff: a.has_handoff,
                handoff_lines: a.handoff_lines,
                asset_count: a.assets.len(),
                extra_doc_count: a.extra_docs.len(),
            })
            .unwrap_or_default();
        let mut orig_digest = None;
        if let Some(a) = artifacts_raw {
            // 历史 done 需求跳过最高 4 MiB 的 `原始需求.md` 全量 SHA-256 与 `handoff.md` 预读，点选时按需懒加载。
            if !is_done {
                if a.has_original {
                    let (preview, digest) = match read_original_capped_with_digest(&a.req_dir) {
                        Some((p, d)) => (p, Some(d)),
                        None => (None, None),
                    };
                    original_cache.insert(id.clone(), preview);
                    orig_digest = digest;
                }
                if a.has_handoff {
                    let text = if let Some(dir_rel) = req_dir_rel {
                        data.vault
                            .read_requirement_handoff_at(id, dir_rel)
                            .ok()
                            .flatten()
                    } else {
                        data.vault.read_requirement_handoff(id).ok().flatten()
                    };
                    handoff_cache.insert(id.clone(), text);
                }
            }
            artifacts_cache.insert(id.clone(), a);
        }
        if let Some(reg) = db {
            if let Ok(Some(sv)) = reg.load_spec_version_ledger(ws_key, id) {
                spec_versions_cache.insert(id.clone(), sv);
            }
            let stored_state = if !is_done {
                reg.load_handoff_state(ws_key, id).ok().flatten()
            } else {
                None
            };
            if let Some(ref st_val) = stored_state {
                handoff_state_cache.insert(id.clone(), st_val.clone());
            }
            let has_handoff_md = artifacts_cache.get(id).is_some_and(|a| a.has_handoff);
            if !is_done && (stored_state.is_some() || has_handoff_md) {
                let doc_digest = gitspace_application::sha256_hex(page.body().as_bytes());
                let spec_ver = spec_versions_cache.get(id).map(|l| l.current_version);
                let wt_tuples: Vec<(String, String, PathBuf)> = linked_wts
                    .iter()
                    .map(|w| (w.repo.clone(), w.branch.clone(), PathBuf::from(&w.path)))
                    .collect();
                let cps = checkpoints_cache.get(id).map(Vec::as_slice).unwrap_or(&[]);
                let staleness = LocalRegistry::evaluate_handoff_staleness_from_live(
                    stored_state.as_ref(),
                    has_handoff_md,
                    &doc_digest,
                    orig_digest.as_deref(),
                    spec_ver,
                    &wt_tuples,
                    cps,
                    &mut wt_probe_cache,
                );
                handoff_staleness_cache.insert(id.clone(), staleness);
            }
        }

        let plan_draft = if is_managed {
            None
        } else {
            drafts_by_id.get(id).map(|d| PlanDraftSummary {
                token: d.token,
                source: d.source,
                workflow: d.workflow,
                repo_count: d.tasks.len(),
                rationale: d.rationale.clone(),
                uncertainties: d.uncertainties.clone(),
            })
        };

        let mut latest_cicd: Vec<CicdLinkSummary> = Vec::new();
        if db.is_some() && !all_cicd_runs.is_empty() {
            let mut seen_cicd = BTreeSet::new();
            for wt in &linked_wts {
                for link in LocalRegistry::cicd_links_from_runs(
                    &all_cicd_runs,
                    &wt.repo,
                    &wt.branch,
                    None,
                    2,
                ) {
                    if seen_cicd.insert((link.run_id.clone(), link.repo_rel.clone())) {
                        latest_cicd.push(link);
                    }
                }
            }
        }
        let delivery_finished = is_managed
            && !assigned_repos.is_empty()
            && assigned_repos.iter().all(|r| finished_repos.contains(r));

        let (machine, human, evidence_stale) = derive_delivery_signals(
            doc.project.as_ref().and_then(|p| p.delivery.as_ref()),
            &assigned_repos,
            &validation_policy,
            is_managed,
        );
        let open_notes = if is_managed && !is_done {
            data.vault.count_open_notes(page)
        } else {
            0
        };
        let summary = build_requirement_summary(&SummaryInput {
            id,
            title: &doc.title,
            has_doc: true,
            is_managed,
            is_investigation,
            approved,
            has_closure,
            state: st,
            round: doc.round.unwrap_or(1),
            year: extract_req_year(Some(&page.path), id),
            tags: &doc.tags,
            assigned_repos: &assigned_repos,
            managed_ready_repos,
            worktrees: &linked_wts,
            latest_cicd: &latest_cicd,
            artifacts: artifacts_summary,
            plan_draft,
            machine,
            human,
            validation_policy: &validation_policy,
            missing_checks: &[],
            open_notes,
            evidence_stale,
            delivery_finished,
        });
        summaries.insert(id.clone(), summary);
    }

    for (id, req) in &data.worktree_reqs {
        if seen_ids.contains(id) {
            continue;
        }
        let linked_wts: Vec<WorktreeLiveStatus> = data
            .live_worktrees
            .iter()
            .filter(|wt| {
                wt.owner_req_id.as_deref() == Some(id.as_str())
                    || matches_requirement_id(id, &wt.branch, Path::new(&wt.path))
            })
            .cloned()
            .collect();
        let summary = build_requirement_summary(&SummaryInput {
            id,
            title: &req.title,
            has_doc: false,
            is_managed: false,
            is_investigation: false,
            approved: false,
            has_closure: false,
            state: "new",
            round: 1,
            year: extract_req_year(None, id),
            tags: &[],
            assigned_repos: &[],
            managed_ready_repos: 0,
            worktrees: &linked_wts,
            latest_cicd: &[],
            artifacts: ArtifactsSummary::default(),
            plan_draft: None,
            machine: None,
            human: None,
            validation_policy: "both",
            missing_checks: &[],
            open_notes: 0,
            evidence_stale: false,
            delivery_finished: false,
        });
        summaries.insert(id.clone(), summary);
    }

    data.summaries = summaries;
    data.handoff_cache = handoff_cache;
    data.original_cache = original_cache;
    data.artifacts_cache = artifacts_cache;
    data.spec_versions_cache = spec_versions_cache;
    data.handoff_state_cache = handoff_state_cache;
    data.handoff_staleness_cache = handoff_staleness_cache;
    data.checkpoints_cache = checkpoints_cache;
    data.recovery_cache = recovery_cache;
}

/// 应用结果须先通过窗口序号核对。已写入后的刷新失败不能当作可重复提交的失败。
pub(super) enum Response {
    Verify(Box<gitspace_application::jobs::Plan>),
    NoVault,
    Ask(VaultPlan, PathBuf),
    Loaded(Snapshot, bool),
    Changed(Notebook, bool),
    Review(Review),
    Changes(Box<changes::Loaded>),
    DeliveryPlan(Box<gitspace_application::delivery::Plan>),
    DeliveryBlocked(String, String, Vec<RepoRecoveryInfo>),
    Reopen(Box<gitspace_application::rounds::Reopen>),
    Prior(Arc<Page>),
    Delivered(Snapshot, Option<Box<delivery::Panel>>, String),
    Published(String, Option<String>),
    BatchStateUpdated(Arc<gitspace_workspace::Shelf>, String),
}

impl Response {
    /// 统一走窗口已存在的串行调度。
    fn outcome(self) -> Outcome {
        Outcome::Work(Box::new(self))
    }
}

/// 只读配置核对与可消费的业务确认计划严格分开。
pub(super) enum Review {
    Inspect(Box<PolicyPlan>),
    Decide(Box<WorkPlan>),
    Trees(Box<trees::Panel>),
    Delivery(Box<delivery::Panel>),
}

/// 同一仓被取消再勾选时恢复分工输入；身份失效的旧仓保留提示供显式移出。
struct Row {
    name: String,
    checked: bool,
    chosen: TaskInput,
    current: Option<TaskInput>,
    item: Entity<InputState>,
    overrides: Entity<InputState>,
}

/// 只承载可编辑内容。立项不开放工作流状态或手工审批字段。
struct Form {
    draft: Proposal,
    id: Entity<InputState>,
    title: Entity<InputState>,
    slug: Entity<InputState>,
    tags: Entity<InputState>,
    body: Entity<TextareaState>,
    evidence: Entity<InputState>,
    remaining: Entity<InputState>,
    rows: Vec<Row>,
}

impl Form {
    /// 当前登记与旧草稿取并集，原仓消失必须由用户明确处理。
    fn new(
        draft: Proposal,
        profile: &gitspace_application::Registration,
        window: &mut Window,
        cx: &mut Context<WorkspacePreview>,
    ) -> io::Result<Self> {
        let mut known = BTreeMap::new();
        for checkout in &profile.repositories {
            let name = checkout
                .relative_path
                .to_str()
                .ok_or_else(|| io::Error::other("仓路径不可表示"))?;
            known.insert(name.to_owned(), TaskInput::for_checkout(checkout)?);
        }
        let mut input = |value: &str, hint: &'static str| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(hint)
                    .default_value(value.to_owned())
            })
        };
        let id = input(&draft.id, "业务编号或默认 ID");
        let title = input(&draft.title, "需求标题");
        let slug = input(
            &draft.slug,
            "可选简短概述（如：工作树中文简述；留空按标题推导）",
        );
        let tags_joined = draft.tags.join(", ");
        let tags = input(&tags_joined, "业务标签（逗号分隔，如：报工, 质检, PDA）");
        let evidence = input(&draft.evidence, "材料、文件位置或复现依据");
        let remaining = input(&draft.remaining, "明确未验证项，若已核实全部请填写「无」");
        let mut rows = vec![];
        if draft.action != Action::Conclude {
            let names = known
                .keys()
                .chain(draft.tasks.keys())
                .cloned()
                .collect::<BTreeSet<_>>();
            for name in names {
                let current = known.remove(&name);
                let saved = draft.tasks.get(&name);
                let chosen = saved
                    .or(current.as_ref())
                    .ok_or_else(|| io::Error::other("仓信息缺失"))?
                    .clone();
                rows.push(Row {
                    name,
                    current,
                    checked: saved.is_some(),
                    item: input(&chosen.item, "本仓的子项、预期结果或调查范围"),
                    overrides: input(&chosen.overrides, "可选需求差量 JSON · 留空继承"),
                    chosen,
                });
            }
        }
        let text = if draft.action == Action::Conclude {
            &draft.conclusion
        } else {
            &draft.body
        };
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .default_value(text.clone())
        });
        Ok(Self {
            draft,
            id,
            title,
            slug,
            tags,
            body,
            evidence,
            remaining,
            rows,
        })
    }

    /// 点击时捕获全部输入，隐藏行不会误入计划。
    fn capture(&self, cx: &App) -> Proposal {
        let mut draft = self.draft.clone();
        if draft.action == Action::Conclude {
            draft.conclusion = self.body.read(cx).value().to_string();
            draft.evidence = self.evidence.read(cx).value().to_string();
            draft.remaining = self.remaining.read(cx).value().to_string();
        } else {
            if draft.action == Action::Create {
                draft.title = self.title.read(cx).value().to_string();
                draft.slug = self.slug.read(cx).value().trim().to_owned();
                draft.tags = gitspace_domain::documents::normalize_tags(
                    self.tags
                        .read(cx)
                        .value()
                        .split([',', '，', ';', '；'])
                        .map(str::to_owned),
                );
                draft.id = self.id.read(cx).value().trim().to_owned();
                draft.body = self.body.read(cx).value().to_string();
            }
            draft.tasks.clear();
            for row in self.rows.iter().filter(|r| r.checked) {
                let mut task = row.chosen.clone();
                task.item = row.item.read(cx).value().to_string();
                task.overrides = row.overrides.read(cx).value().to_string();
                draft.tasks.insert(row.name.clone(), task);
            }
        }
        draft
    }
}

/// 列表项焦点：既支持已保存的文档/草稿，也支持由活跃工作树自动聚合出的未建档需求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ItemFocus {
    Saved(Focus),
    Worktree(String),
}

/// 左侧列表展示真实文档、未发布草稿以及仅存在于活跃工作树的需求。
pub(super) struct Entry {
    pub(super) focus: ItemFocus,
    pub(super) title: String,
    pub(super) id: String,
    pub(super) state_raw: String,
    pub(super) state_label: String,
    pub(super) governance: Option<GovernanceMode>,
    pub(super) rel_path: Option<PathBuf>,
    pub(super) tags: Vec<String>,
    pub(super) year: Option<String>,
    pub(super) repos: Vec<String>,
    pub(super) has_pending_draft: bool,
    pub(super) wt_count: usize,
    pub(super) idle_wt_count: usize,
    pub(super) drift_count: usize,
    pub(super) is_blocked: bool,
    pub(super) bucket: WorkBucket,
}

impl Entry {
    /// 返回在 `Board::update` 中预计算的唯一业务队列桶（渲染零分配）。
    pub(super) fn bucket(&self) -> WorkBucket {
        self.bucket
    }
}

/// 需求左侧分组树投影行（供 `uniform_list` 虚拟滚动渲染）。
#[derive(Clone, Debug)]
pub(super) enum WorkTreeRow {
    Dir {
        key: String,
        name: String,
        depth: usize,
        count: usize,
        folded: bool,
    },
    Item {
        entry_idx: usize,
        depth: usize,
    },
}

/// 构建目录树的临时树节点。
#[derive(Default)]
struct WorkNode {
    dirs: BTreeMap<String, WorkNode>,
    items: Vec<usize>,
}

impl WorkNode {
    fn count(&self) -> usize {
        self.items.len() + self.dirs.values().map(WorkNode::count).sum::<usize>()
    }

    fn is_hoistable_req(&self, name: &str) -> bool {
        self.dirs.is_empty() && self.items.len() == 1 && name.contains("__")
    }

    fn flatten(
        &self,
        prefix: &str,
        depth: usize,
        entries: &[Entry],
        folded: &BTreeSet<String>,
        searching: bool,
        out: &mut Vec<WorkTreeRow>,
    ) {
        let mut hoisted: Vec<usize> = Vec::new();
        let mut dir_names: Vec<&String> = self.dirs.keys().collect();
        let is_year = |s: &str| s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit());
        let is_month = |s: &str| {
            s.len() == 2
                && s.bytes().all(|b| b.is_ascii_digit())
                && matches!(s.parse::<u8>(), Ok(1..=12))
        };
        dir_names.sort_by(|a, b| match (is_year(a), is_year(b)) {
            (true, true) => b.cmp(a),
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            (false, false) => match (is_month(a), is_month(b)) {
                (true, true) => b.cmp(a),
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                (false, false) => a.cmp(b),
            },
        });
        for name in dir_names {
            let Some(child) = self.dirs.get(name) else {
                continue;
            };
            if child.is_hoistable_req(name) {
                hoisted.extend(child.items.iter().copied());
                continue;
            }
            let mut compact_name = name.clone();
            let mut node = child;
            while node.items.is_empty() && node.dirs.len() == 1 {
                let Some((sub_name, sub_node)) = node.dirs.iter().next() else {
                    break;
                };
                if sub_node.is_hoistable_req(sub_name) {
                    break;
                }
                compact_name.push('/');
                compact_name.push_str(sub_name);
                node = sub_node;
            }
            let key = format!("{prefix}/{compact_name}");
            let is_folded = !searching && folded.contains(&key);
            out.push(WorkTreeRow::Dir {
                key: key.clone(),
                name: compact_name,
                depth,
                count: node.count(),
                folded: is_folded,
            });
            if !is_folded {
                node.flatten(&key, depth + 1, entries, folded, searching, out);
            }
        }
        let mut items: Vec<usize> = self.items.iter().chain(hoisted.iter()).copied().collect();
        items.sort_by(|a, b| entries[*b].id.cmp(&entries[*a].id));
        for entry_idx in items {
            out.push(WorkTreeRow::Item { entry_idx, depth });
        }
    }
}

/// 将可见需求项按目录树、状态、仓库或平铺模式投影为虚拟列表行。
fn build_work_rows(
    entries: &[Entry],
    req_root_dir: &str,
    group_by: WorkGroupBy,
    folded: &BTreeSet<String>,
    searching: bool,
) -> Vec<WorkTreeRow> {
    match group_by {
        WorkGroupBy::Flat => (0..entries.len())
            .map(|entry_idx| WorkTreeRow::Item {
                entry_idx,
                depth: 0,
            })
            .collect(),
        WorkGroupBy::Status => {
            let mut buckets: [(&'static str, &'static str, Vec<usize>); 6] = [
                ("@st:triage", "待分诊", Vec::new()),
                ("@st:ready", "已立项", Vec::new()),
                ("@st:active", "进行中", Vec::new()),
                ("@st:review", "验收中", Vec::new()),
                ("@st:draft", "本地草稿", Vec::new()),
                ("@st:done", "已完成", Vec::new()),
            ];
            for (idx, e) in entries.iter().enumerate() {
                if e.state_raw == "draft" {
                    buckets[4].2.push(idx);
                    continue;
                }
                match e.bucket() {
                    WorkBucket::Triage => buckets[0].2.push(idx),
                    WorkBucket::Ready => buckets[1].2.push(idx),
                    WorkBucket::InProgress => buckets[2].2.push(idx),
                    WorkBucket::Review => buckets[3].2.push(idx),
                    WorkBucket::Done => buckets[5].2.push(idx),
                }
            }
            let mut out = Vec::new();
            for (key, name, idxs) in buckets {
                if idxs.is_empty() {
                    continue;
                }
                let is_folded = !searching && folded.contains(key);
                out.push(WorkTreeRow::Dir {
                    key: key.to_owned(),
                    name: name.to_owned(),
                    depth: 0,
                    count: idxs.len(),
                    folded: is_folded,
                });
                if !is_folded {
                    for entry_idx in idxs {
                        out.push(WorkTreeRow::Item {
                            entry_idx,
                            depth: 1,
                        });
                    }
                }
            }
            out
        }
        WorkGroupBy::Repository => {
            let mut by_repo: BTreeMap<String, Vec<usize>> = BTreeMap::new();
            for (idx, e) in entries.iter().enumerate() {
                if e.repos.is_empty() {
                    by_repo.entry("未绑定仓库".into()).or_default().push(idx);
                } else {
                    for r in &e.repos {
                        by_repo.entry(r.clone()).or_default().push(idx);
                    }
                }
            }
            let mut out = Vec::new();
            for (repo, idxs) in by_repo {
                let key = format!("@repo:{repo}");
                let is_folded = !searching && folded.contains(&key);
                out.push(WorkTreeRow::Dir {
                    key: key.clone(),
                    name: repo,
                    depth: 0,
                    count: idxs.len(),
                    folded: is_folded,
                });
                if !is_folded {
                    for entry_idx in idxs {
                        out.push(WorkTreeRow::Item {
                            entry_idx,
                            depth: 1,
                        });
                    }
                }
            }
            out
        }
        WorkGroupBy::DirectoryTree => {
            let mut draft_indices = Vec::new();
            let mut worktree_indices = Vec::new();
            let mut root_node = WorkNode::default();
            let req_root_clean = req_root_dir.trim_matches('/');
            for (idx, entry) in entries.iter().enumerate() {
                match &entry.focus {
                    ItemFocus::Saved(Focus::Draft(_)) => draft_indices.push(idx),
                    ItemFocus::Worktree(_) => worktree_indices.push(idx),
                    ItemFocus::Saved(Focus::Page(_, _)) => {
                        let mut cursor = &mut root_node;
                        if let Some(rel) = &entry.rel_path
                            && let Some(parent) = rel.parent()
                        {
                            let mut parts = parent
                                .components()
                                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                                .filter(|s| !s.is_empty() && s != ".")
                                .peekable();
                            if !req_root_clean.is_empty()
                                && parts.peek().is_some_and(|p| p == req_root_clean)
                            {
                                let _ = parts.next();
                            }
                            for seg in parts {
                                cursor = cursor.dirs.entry(seg).or_default();
                            }
                        }
                        cursor.items.push(idx);
                    }
                }
            }
            let mut out = Vec::new();
            if !draft_indices.is_empty() {
                let key = "@group:drafts".to_owned();
                let is_folded = !searching && folded.contains(&key);
                out.push(WorkTreeRow::Dir {
                    key: key.clone(),
                    name: "草稿".into(),
                    depth: 0,
                    count: draft_indices.len(),
                    folded: is_folded,
                });
                if !is_folded {
                    for entry_idx in draft_indices {
                        out.push(WorkTreeRow::Item {
                            entry_idx,
                            depth: 1,
                        });
                    }
                }
            }
            if !worktree_indices.is_empty() {
                let key = "@group:worktrees".to_owned();
                let is_folded = !searching && folded.contains(&key);
                out.push(WorkTreeRow::Dir {
                    key: key.clone(),
                    name: "活跃工作树（待建档）".into(),
                    depth: 0,
                    count: worktree_indices.len(),
                    folded: is_folded,
                });
                if !is_folded {
                    worktree_indices.sort_by(|a, b| entries[*b].id.cmp(&entries[*a].id));
                    for entry_idx in worktree_indices {
                        out.push(WorkTreeRow::Item {
                            entry_idx,
                            depth: 1,
                        });
                    }
                }
            }
            root_node.flatten("@req", 0, entries, folded, searching, &mut out);
            out
        }
    }
}

type ActiveMdCache = std::cell::RefCell<
    Option<(
        (String, String, bool),
        Arc<super::documents::CompiledMarkdown>,
    )>,
>;

/// 内嵌需求工作台状态。仅对所属工作区和本次快照有效。
pub(super) struct Board {
    data: Snapshot,
    search: Entity<InputState>,
    _changes: Subscription,
    scroll: UniformListScrollHandle,
    panes: Entity<ResizableState>,
    pub(super) list_focus: FocusHandle,
    _sizing: Subscription,
    pub(super) query: WorkQuery,
    pub(super) view_mode: WorkViewMode,
    pub(super) active_tab: WorkTab,
    pub(super) spec_doc_tab: SpecDocTab,
    pub(in crate::preview) sidebar_collapsed: bool,
    pub(super) available_tags: Vec<(String, usize)>,
    pub(super) available_repos: Vec<String>,
    pub(super) available_years: Vec<String>,
    pub(super) entries: Vec<Entry>,
    pub(super) folded_dirs: BTreeSet<String>,
    pub(super) tree_rows: Vec<WorkTreeRow>,
    pub(super) batch_mode: bool,
    pub(super) selected_ids: BTreeSet<String>,
    pub(super) last_selected_id: Option<String>,
    current: Option<Focus>,
    selected_worktree: Option<String>,
    form: Option<Form>,
    pub(super) inline_editor: Option<InlineBodyEditor>,
    pub(super) inline_saving: bool,
    pub(super) show_workspace_meta: bool,
    pub(super) show_dod_details: bool,
    pub(super) show_spec_versions: bool,
    pub(super) spec_diff_pair: Option<(u64, u64)>,
    pub(super) show_handoff_l2: bool,
    pub(super) spec_ver_editor: Option<SpecVersionInlineForm>,
    pub(super) expanded_rounds: BTreeSet<u64>,
    pub(super) review: Option<Review>,
    pub(super) changes: Option<changes::Panel>,
    /// 当前需求打开证据/交付面板失败时的内联阻因（`(req_id, message)`），避免只进通知铃铛。
    pub(super) delivery_error: Option<(String, String)>,
    /// 需求正文、交接摘要与原始需求的预编译 Markdown LRU 缓存（避免逐帧重新解析）。
    md_cache: std::cell::RefCell<super::documents::DocLru<Arc<super::documents::CompiledMarkdown>>>,
    /// 单槽活跃 Markdown 缓存（原文 > 512 KiB 时也复用，避免详情页每帧重编译）。
    active_md: ActiveMdCache,
    repo: usize,
    pick_seq: u64,
    _pick_save: Option<Task<()>>,
}

impl Board {
    /// 只读访问当前需求库中已加载的文档页，供 Git 视图与命令中心关联。
    pub(super) fn pages(&self) -> impl Iterator<Item = &Arc<Page>> {
        self.data.shelf.library.pages.values()
    }

    /// 只读访问当前需求库文档存储句柄，供变更页受控更新轻量需求状态。
    pub(super) fn vault(&self) -> &LocalVault {
        &self.data.vault
    }

    /// 只读访问当前快照的文档库（用于链接解析与会话目录文档查询）。
    pub(super) fn library(&self) -> &gitspace_application::documents::Library {
        &self.data.shelf.library
    }

    /// 只读访问本工作区检测到的全部本地开发模板工作树（`.templates`）。
    pub(super) fn template_worktrees(&self) -> &[WorktreeLink] {
        &self.data.template_worktrees
    }

    /// 统计当前列表中正式需求文档数与仅存在于活跃工作树的待建档项数。
    pub(super) fn entry_doc_and_wt_counts(&self) -> (usize, usize) {
        let mut docs = 0usize;
        let mut wt_only = 0usize;
        for e in &self.entries {
            match e.focus {
                ItemFocus::Worktree(_) => wt_only += 1,
                ItemFocus::Saved(_) => docs += 1,
            }
        }
        (docs, wt_only)
    }

    /// 返回当前筛选结果中正式已建档需求（`Focus::Page`）可见数，不含独立草稿。
    pub(super) fn visible_req_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| matches!(e.focus, ItemFocus::Saved(Focus::Page(_, _))))
            .count()
    }

    /// 根据需求编号查询预计算的 `WorkBucket`（供命令中心等跨视图复用）。
    pub(super) fn bucket_for_id(&self, id: &str) -> Option<WorkBucket> {
        self.entries.iter().find(|e| e.id == id).map(Entry::bucket)
    }

    /// 返回当前筛选结果下所有可批量修改状态的已建档需求 ID（按展示顺序）。
    pub(super) fn selectable_entry_ids(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|e| matches!(e.focus, ItemFocus::Saved(Focus::Page(_, _))))
            .map(|e| e.id.clone())
            .collect()
    }

    /// 返回指定分组目录键下所有可批量选择的需求 ID。
    pub(super) fn group_selectable_ids(&self, dir_key: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut in_group = false;
        let mut group_depth = 0usize;
        for row in &self.tree_rows {
            match row {
                WorkTreeRow::Dir { key, depth, .. } => {
                    if in_group && *depth <= group_depth {
                        break;
                    }
                    if key == dir_key {
                        in_group = true;
                        group_depth = *depth;
                    }
                }
                WorkTreeRow::Item { entry_idx, .. } if in_group => {
                    if let Some(e) = self.entries.get(*entry_idx)
                        && matches!(e.focus, ItemFocus::Saved(Focus::Page(_, _)))
                    {
                        out.push(e.id.clone());
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// 批量设置已勾选轻量需求状态（跳过受管需求，仅执行一次刷新与汇总提示）。
    pub(super) fn toggle_batch_selection(&mut self, id: &str, shift: bool) {
        let ordered = self.selectable_entry_ids();
        if shift
            && let Some(anchor) = self.last_selected_id.clone()
            && let (Some(a), Some(b)) = (
                ordered.iter().position(|x| x == &anchor),
                ordered.iter().position(|x| x == id),
            )
        {
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            for item in &ordered[lo..=hi] {
                self.selected_ids.insert(item.clone());
            }
            self.last_selected_id = Some(id.to_owned());
            return;
        }
        if !self.selected_ids.remove(id) {
            self.selected_ids.insert(id.to_owned());
        }
        self.last_selected_id = Some(id.to_owned());
    }

    /// 只读访问当前需求库中已出现的业务标签及频次统计（频次降序）。
    pub(super) fn available_tags(&self) -> &[(String, usize)] {
        &self.available_tags
    }

    /// 读取或预编译需求详情页 Markdown 缓存（16 条 / 4 MiB；> 512 KiB 写入单槽活跃缓存）。
    pub(super) fn compiled_markdown(
        &self,
        slot: &str,
        text: &str,
        dark: bool,
    ) -> Arc<super::documents::CompiledMarkdown> {
        use std::hash::{Hash, Hasher};
        // 对超长文本使用长度+首尾采样指纹避免每帧对全文做 Hasher 扫描。
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        if text.len() <= 32 * 1024 {
            text.hash(&mut hasher);
        } else {
            let head_end = (0..=4096.min(text.len()))
                .rev()
                .find(|&i| text.is_char_boundary(i))
                .unwrap_or(0);
            let tail_start = (text.len().saturating_sub(4096)..=text.len())
                .find(|&i| text.is_char_boundary(i))
                .unwrap_or(text.len());
            text.len().hash(&mut hasher);
            text[..head_end].hash(&mut hasher);
            text[tail_start..].hash(&mut hasher);
        }
        let ver = format!("{}:{:016x}", text.len(), hasher.finish());
        let key = (slot.to_owned(), ver, dark);
        if let Ok(mut cache) = self.md_cache.try_borrow_mut()
            && let Some(hit) = cache.get(&key)
        {
            return hit;
        }
        if let Ok(active) = self.active_md.try_borrow()
            && let Some((active_key, val)) = active.as_ref()
            && *active_key == key
        {
            return Arc::clone(val);
        }
        let compiled = Arc::new(super::documents::CompiledMarkdown::compile(text, 0, dark));
        if text.len() <= 512 * 1024 {
            if let Ok(mut cache) = self.md_cache.try_borrow_mut() {
                let est_bytes = text.len().saturating_mul(4).max(1024);
                cache.insert(key, Arc::clone(&compiled), est_bytes);
            }
        } else if let Ok(mut active) = self.active_md.try_borrow_mut() {
            *active = Some((key, Arc::clone(&compiled)));
        }
        compiled
    }

    /// 按需求 ID 读取预聚合的 `RequirementSummary`。
    pub(super) fn summary(&self, id: &str) -> Option<&RequirementSummary> {
        self.data.summaries.get(id)
    }

    /// 读取当前预取的 `handoff.md` 内容。
    pub(super) fn cached_handoff(&self, id: &str) -> Option<&str> {
        self.data.handoff_cache.get(id)?.as_deref()
    }

    /// 读取当前预取的 `原始需求.md` 内容。
    pub(super) fn cached_original(&self, id: &str) -> Option<&str> {
        self.data.original_cache.get(id)?.as_deref()
    }

    /// 读取当前预取的三层产物信息。
    pub(super) fn cached_artifacts(&self, id: &str) -> Option<&RequirementArtifacts> {
        self.data.artifacts_cache.get(id)
    }

    /// 读取已缓存的需求业务版本台账。
    pub(super) fn cached_spec_versions(
        &self,
        id: &str,
    ) -> Option<&gitspace_domain::spec_versions::SpecVersionLedger> {
        self.data.spec_versions_cache.get(id)
    }

    /// 读取已缓存的第二层结构化交接状态。
    pub(super) fn cached_handoff_state(
        &self,
        id: &str,
    ) -> Option<&gitspace_application::handoff::HandoffState> {
        self.data.handoff_state_cache.get(id)
    }

    /// 读取已缓存的交接过期评估结果。
    pub(super) fn cached_handoff_staleness(
        &self,
        id: &str,
    ) -> Option<&gitspace_application::handoff::HandoffStaleness> {
        self.data.handoff_staleness_cache.get(id)
    }

    /// 读取某需求指定仓库的最新检查点（最新在前匹配）。
    pub(super) fn latest_checkpoint_for(
        &self,
        req_id: &str,
        repo: &str,
    ) -> Option<&gitspace_domain::checkpoints::CheckpointEntry> {
        self.data
            .checkpoints_cache
            .get(req_id)?
            .iter()
            .rev()
            .find(|c| c.repo == repo)
    }

    /// 读取需求对应的待审立项草案（`Action::Adopt`）。
    pub(super) fn adopt_draft(&self, id: &str) -> Option<&Proposal> {
        self.data
            .book
            .drafts
            .values()
            .find(|d| d.action == Action::Adopt && d.id == id)
    }

    /// 实时同步「需求立项必须人工审核」配置与来源（供设置变更后立即刷新提示条）。
    pub(super) fn set_approval_policy(&mut self, manual: bool, source: String) {
        self.data.require_manual_approval = manual;
        self.data.approval_policy_source = source;
    }

    /// 返回严格去重后的 5 桶需求与草案统计（主记录与附着草案绝不重复累加）。
    pub(super) fn requirement_counts(&self) -> RequirementCounts {
        compute_requirement_counts(
            &self.data.shelf.library.pages,
            &self.data.book.drafts,
            &self.data.summaries,
            &self.data.worktree_reqs,
        )
    }

    /// 计算供空间事件总线投影使用的轻量计数 `(triage, drafts, idle_wts, active)`。
    pub(super) fn projection_counts(&self) -> (usize, usize, usize, usize) {
        let counts = self.requirement_counts();
        let idle_wts = self
            .data
            .summaries
            .values()
            .map(|s| s.idle_worktree_count)
            .sum();
        (
            counts.triage,
            counts.total_drafts(),
            idle_wts,
            counts.active(),
        )
    }

    /// 返回当前生效的多选标签筛选个数。
    pub(super) fn tag_filter_count(&self) -> usize {
        self.query.tags.len()
    }

    /// 清空全部标签筛选条件并刷新列表。
    pub(super) fn clear_tag_filters(&mut self, cx: &App) {
        self.query.tags.clear();
        self.update(cx);
    }

    /// 返回指定需求的受管工作树健康与恢复诊断列表（只读缓存，渲染层零 I/O）。
    pub(super) fn recovery_for(&self, id: &str) -> &[RepoRecoveryInfo] {
        self.data
            .recovery_cache
            .get(id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// 返回当前选中需求项的 `(编号, 状态标签)` 轻量摘要。
    pub(super) fn selected_summary(&self) -> Option<(String, String)> {
        let cur = self.active_focus()?;
        let entry = self.entries.iter().find(|e| e.focus == cur)?;
        let label = if entry.bucket == WorkBucket::Ready && entry.state_raw == "new" {
            "已立项".to_owned()
        } else {
            entry.state_label.clone()
        };
        Some((entry.id.clone(), label))
    }

    /// 返回当前文档库根路径。
    pub(super) fn vault_root_path(&self) -> &Path {
        self.data.vault.root()
    }

    /// 当前列表高亮焦点（统一映射文档/草稿与工作树聚合需求）。
    pub(super) fn active_focus(&self) -> Option<ItemFocus> {
        if let Some(id) = &self.selected_worktree {
            Some(ItemFocus::Worktree(id.clone()))
        } else {
            self.current.clone().map(ItemFocus::Saved)
        }
    }

    /// 当前选中的需求 ID（文档、草稿或未建档工作树）。
    pub(super) fn active_req_id(&self) -> Option<String> {
        if let Some(id) = &self.selected_worktree {
            return Some(id.clone());
        }
        match &self.current {
            Some(Focus::Page(id, _)) => Some(id.clone()),
            Some(Focus::Draft(tok)) => self.data.book.drafts.get(tok).map(|d| d.id.clone()),
            None => None,
        }
    }

    /// 当前选中的仅工作树需求（未建档）。
    pub(super) fn worktree_req(&self) -> Option<&DiscoveredReq> {
        let id = self.selected_worktree.as_deref()?;
        self.data.worktree_reqs.get(id)
    }

    /// 定位并选中指定需求 ID（优先已建档文档，其次活跃工作树聚合需求）。
    pub(super) fn select_id(&mut self, id: &str, cx: &App) -> bool {
        if self.inline_editor.is_some() {
            return false;
        }
        if let Some(page) = self.data.shelf.library.pages.get(id) {
            let round = page.document.round.unwrap_or_default();
            self.query.queue = WorkQueueFilter::All;
            self.query.clear_extra_filters();
            self.query.search.clear();
            self.view_mode = WorkViewMode::Workbench;
            self.selected_worktree = None;
            self.current = Some(Focus::Page(id.to_owned(), round));
            self.form = None;
            self.review = None;
            self.changes = None;
            self.delivery_error = None;
            self.active_tab = WorkTab::Spec;
            self.update(cx);
            self.unfold_selected();
            self.rebuild_tree(cx);
            true
        } else if self.data.worktree_reqs.contains_key(id) {
            self.query.queue = WorkQueueFilter::All;
            self.query.clear_extra_filters();
            self.query.search.clear();
            self.view_mode = WorkViewMode::Workbench;
            self.current = None;
            self.selected_worktree = Some(id.to_owned());
            self.form = None;
            self.review = None;
            self.changes = None;
            self.delivery_error = None;
            self.active_tab = WorkTab::Spec;
            self.update(cx);
            self.unfold_selected();
            self.rebuild_tree(cx);
            true
        } else {
            false
        }
    }

    /// 只读策略核对不持有未保存的表单。
    pub(super) fn has_form(&self) -> bool {
        self.form.is_some() || self.inline_editor.is_some()
    }

    /// 同步搜索框文本与领域层 `WorkQuery`，并重算列表/分组行与筛选选项集合。
    pub(super) fn update(&mut self, cx: &App) {
        self.query.search = self.search.read(cx).value().to_string();
        let mut rows = vec![];
        let mut tag_counts: BTreeMap<String, (String, usize)> = BTreeMap::new();
        let mut repos_set: BTreeSet<String> = BTreeSet::new();
        let mut years_set: BTreeSet<String> = BTreeSet::new();

        for draft in self.data.book.drafts.values() {
            if matches!(draft.action, Action::Adopt | Action::Conclude)
                && self.data.shelf.library.pages.contains_key(&draft.id)
            {
                // 已存在原文档的 `Adopt`/`Conclude` 草案归属于原需求，不作为独立列表行重复计数。
                continue;
            }
            for tag in &draft.tags {
                let norm = tag.to_lowercase();
                tag_counts
                    .entry(norm)
                    .and_modify(|(_, c)| *c += 1)
                    .or_insert_with(|| (tag.clone(), 1));
            }
            let repos: Vec<String> = draft.tasks.keys().cloned().collect();
            for r in &repos {
                repos_set.insert(r.clone());
            }
            rows.push(Entry {
                focus: ItemFocus::Saved(Focus::Draft(draft.token)),
                title: if draft.title.trim().is_empty() {
                    "未命名草稿".into()
                } else {
                    draft.title.clone()
                },
                id: draft.id.clone(),
                state_raw: "draft".into(),
                state_label: "草稿".into(),
                governance: Some(GovernanceMode::Triage),
                rel_path: None,
                tags: draft.tags.clone(),
                year: extract_req_year(None, &draft.id),
                repos,
                has_pending_draft: false,
                wt_count: 0,
                idle_wt_count: 0,
                drift_count: 0,
                is_blocked: false,
                bucket: WorkBucket::Triage,
            });
        }

        let mut seen_ids = BTreeSet::new();
        let mut req_rows = vec![];
        for (id, p) in &self.data.shelf.library.pages {
            let d = &p.document;
            if d.kind != Kind::Requirement {
                continue;
            }
            seen_ids.insert(id.clone());
            let summary = self.data.summaries.get(id);
            let raw_state = d.state.as_deref().unwrap_or("new");
            let state_label = requirement_state_label(raw_state).to_owned();
            let mut item_repos: BTreeSet<String> = BTreeSet::new();
            if let Some(s) = summary {
                for r in &s.assigned_repos {
                    item_repos.insert(r.clone());
                }
                for w in &s.worktrees {
                    item_repos.insert(w.repo.clone());
                }
            } else if let Some(req) = self.data.worktree_reqs.get(id) {
                for w in &req.worktrees {
                    item_repos.insert(w.repo.clone());
                }
            }
            let repos_vec: Vec<String> = item_repos.into_iter().collect();
            for r in &repos_vec {
                repos_set.insert(r.clone());
            }
            let year = summary
                .and_then(|s| s.year.clone())
                .or_else(|| extract_req_year(Some(&p.path), id));
            if let Some(ref y) = year {
                years_set.insert(y.clone());
            }
            for tag in &d.tags {
                let norm = tag.to_lowercase();
                tag_counts
                    .entry(norm)
                    .and_modify(|(_, c)| *c += 1)
                    .or_insert_with(|| (tag.clone(), 1));
            }
            let wt_count = summary.map(|s| s.worktrees.len()).unwrap_or_else(|| {
                self.data
                    .worktree_reqs
                    .get(id)
                    .map_or(0, |r| r.worktrees.len())
            });
            let idle_wt_count = summary.map_or(0, |s| s.idle_worktree_count);
            let drift_count = summary.map_or(0, |s| s.drift_warnings.len());
            let is_blocked = summary.is_some_and(|s| s.block_drift_count > 0)
                || (d.project.is_some() && !self.data.approved.contains(id));
            let has_pending_draft =
                d.project.is_none() && summary.is_some_and(|s| s.plan_draft.is_some());
            let governance = summary.map(|s| s.governance);
            let bucket = classify_work_item(&WorkItemMeta {
                id: id.clone(),
                title: d.title.clone(),
                slug: d.slug.clone(),
                state: raw_state.to_owned(),
                governance,
                is_draft: false,
                has_pending_draft,
                is_blocked,
                year: year.clone(),
                tags: d.tags.clone(),
                repos: repos_vec.clone(),
                worktree_count: wt_count,
                dirty_worktrees: 0,
                idle_worktrees: idle_wt_count,
            });
            req_rows.push(Entry {
                focus: ItemFocus::Saved(Focus::Page(id.clone(), d.round.unwrap_or_default())),
                title: d.title.clone(),
                id: id.clone(),
                state_raw: raw_state.to_owned(),
                state_label,
                governance,
                rel_path: Some(p.path.clone()),
                tags: d.tags.clone(),
                year,
                repos: repos_vec,
                has_pending_draft,
                wt_count,
                idle_wt_count,
                drift_count,
                is_blocked,
                bucket,
            });
        }

        for (id, req) in &self.data.worktree_reqs {
            if seen_ids.contains(id) {
                continue;
            }
            let summary = self.data.summaries.get(id);
            let repos_vec: Vec<String> = req
                .worktrees
                .iter()
                .map(|w| w.repo.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            for r in &repos_vec {
                repos_set.insert(r.clone());
            }
            let year = extract_req_year(None, id);
            if let Some(ref y) = year {
                years_set.insert(y.clone());
            }
            req_rows.push(Entry {
                focus: ItemFocus::Worktree(id.clone()),
                title: req.title.clone(),
                id: id.clone(),
                state_raw: "new".into(),
                state_label: "未建档".into(),
                governance: Some(GovernanceMode::Triage),
                rel_path: None,
                tags: Vec::new(),
                year,
                repos: repos_vec,
                has_pending_draft: false,
                wt_count: req.worktrees.len(),
                idle_wt_count: summary.map_or(0, |s| s.idle_worktree_count),
                drift_count: summary.map_or(0, |s| s.drift_warnings.len()),
                is_blocked: false,
                bucket: WorkBucket::Triage,
            });
        }

        req_rows.sort_by(|a, b| b.id.cmp(&a.id));
        rows.extend(req_rows);

        let mut available: Vec<(String, usize)> = tag_counts.into_values().collect();
        available.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        self.available_tags = available;
        self.available_repos = repos_set.into_iter().collect();
        let mut years: Vec<String> = years_set.into_iter().collect();
        years.sort_by(|a, b| b.cmp(a));
        self.available_years = years;

        let valid_tags: BTreeSet<String> = self
            .available_tags
            .iter()
            .map(|(t, _)| t.to_lowercase())
            .collect();
        self.query.tags.retain(|k| valid_tags.contains(k));
        if self
            .query
            .repo
            .as_ref()
            .is_some_and(|r| !self.available_repos.contains(r))
        {
            self.query.repo = None;
        }
        if self
            .query
            .year
            .as_ref()
            .is_some_and(|y| !self.available_years.contains(y))
        {
            self.query.year = None;
        }

        rows.retain(|e| {
            let dirty_wts = self.data.summaries.get(&e.id).map_or(0, |s| {
                s.worktrees
                    .iter()
                    .filter(|w| w.dirty_count > 0 || w.untracked_count > 0)
                    .count()
            });
            let meta = WorkItemMeta {
                id: e.id.clone(),
                title: e.title.clone(),
                slug: self
                    .data
                    .shelf
                    .library
                    .pages
                    .get(&e.id)
                    .and_then(|p| p.document.slug.clone()),
                state: e.state_raw.clone(),
                governance: e.governance,
                is_draft: e.state_raw == "draft",
                has_pending_draft: e.has_pending_draft,
                is_blocked: e.is_blocked,
                year: e.year.clone(),
                tags: e.tags.clone(),
                repos: e.repos.clone(),
                worktree_count: e.wt_count,
                dirty_worktrees: dirty_wts,
                idle_worktrees: e.idle_wt_count,
            };
            matches_query(&meta, &self.query)
        });

        let cur = self.active_focus();
        let panel_open = self.form.is_some()
            || self.inline_editor.is_some()
            || self.review.is_some()
            || self.changes.is_some();
        if !panel_open && !rows.iter().any(|r| Some(&r.focus) == cur.as_ref()) {
            match rows.first().map(|r| &r.focus) {
                Some(ItemFocus::Saved(f)) => {
                    self.current = Some(f.clone());
                    self.selected_worktree = None;
                }
                Some(ItemFocus::Worktree(id)) => {
                    self.current = None;
                    self.selected_worktree = Some(id.clone());
                }
                None => {
                    self.current = None;
                    self.selected_worktree = None;
                }
            }
        }
        self.entries = rows;
        self.rebuild_tree(cx);
    }

    /// 依据当前过滤结果、分组方式与折叠状态重建可视行。
    pub(super) fn rebuild_tree(&mut self, cx: &App) {
        let searching = !self.search.read(cx).value().trim().is_empty();
        self.tree_rows = build_work_rows(
            &self.entries,
            self.data.vault.layout().requirements.as_str(),
            self.query.group_by,
            &self.folded_dirs,
            searching,
        );
        self.locate();
    }

    /// 展开当前选中项所属的所有祖先目录。
    fn unfold_selected(&mut self) {
        if self.query.group_by != WorkGroupBy::DirectoryTree {
            return;
        }
        let Some(cur) = self.active_focus() else {
            return;
        };
        let Some(entry_idx) = self.entries.iter().position(|e| e.focus == cur) else {
            return;
        };
        let full = build_work_rows(
            &self.entries,
            self.data.vault.layout().requirements.as_str(),
            WorkGroupBy::DirectoryTree,
            &BTreeSet::new(),
            false,
        );
        let mut stack: Vec<(usize, String)> = Vec::new();
        for row in full {
            match row {
                WorkTreeRow::Dir { key, depth, .. } => {
                    while stack.last().is_some_and(|(d, _)| *d >= depth) {
                        stack.pop();
                    }
                    stack.push((depth, key));
                }
                WorkTreeRow::Item {
                    entry_idx: idx,
                    depth,
                } => {
                    if idx == entry_idx {
                        for (d, k) in &stack {
                            if *d < depth {
                                self.folded_dirs.remove(k);
                            }
                        }
                        break;
                    }
                }
            }
        }
    }

    /// 收集当前可见需求集合下的全部目录/分组键（供一键折叠全部）。
    pub(super) fn all_dir_keys(&self) -> BTreeSet<String> {
        build_work_rows(
            &self.entries,
            self.data.vault.layout().requirements.as_str(),
            self.query.group_by,
            &BTreeSet::new(),
            false,
        )
        .into_iter()
        .filter_map(|row| match row {
            WorkTreeRow::Dir { key, .. } => Some(key),
            WorkTreeRow::Item { .. } => None,
        })
        .collect()
    }

    /// 保留同一对象在列表中的滚动位置。
    fn locate(&self) {
        let cur = self.active_focus();
        if let Some(pos) = self.tree_rows.iter().position(|row| match row {
            WorkTreeRow::Item { entry_idx, .. } => self
                .entries
                .get(*entry_idx)
                .is_some_and(|r| Some(&r.focus) == cur.as_ref()),
            WorkTreeRow::Dir { .. } => false,
        }) {
            self.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
        }
    }

    /// 原文只从本次单区集合取得。
    pub(super) fn page(&self) -> Option<&Arc<Page>> {
        let Focus::Page(id, round) = self.current.as_ref()? else {
            return None;
        };
        self.data
            .shelf
            .library
            .pages
            .get(id)
            .filter(|p| p.document.round.unwrap_or_default() == *round)
    }

    /// 当前选择的草稿。
    pub(super) fn draft(&self) -> Option<&Proposal> {
        let Focus::Draft(token) = self.current.as_ref()? else {
            return None;
        };
        self.data.book.drafts.get(token)
    }

    /// 首页搜索不抢占正在输入的正文。
    pub(super) fn focus_search(&self, window: &mut Window, cx: &mut App) {
        if self.form.is_none() && self.inline_editor.is_none() && self.changes.is_none() {
            self.search.read(cx).focus_handle(cx).focus(window, cx)
        }
    }

    /// 底部明确区分草稿、计划和已确认的需求。
    pub(super) fn status(&self) -> String {
        if let Some(p) = &self.changes {
            return p.status();
        }
        if let Some(Review::Trees(page)) = &self.review {
            return page.status();
        }
        if let Some(Review::Delivery(page)) = &self.review {
            return page.status();
        }
        if let Some(Review::Decide(plan)) = &self.review {
            return if plan.allowed() {
                "待确认 · 仅更新本区主记录及收据，不执行 Git 或安装".into()
            } else {
                "配置冲突 · 请核对选中仓的差量和来源".into()
            };
        }
        if self.form.is_some() || self.inline_editor.is_some() {
            return "正在编辑 · 暂存或保存后生效".into();
        }
        if let Some(message) = &self.data.shelf.warning {
            return format!("{message} · 请在文档页核对");
        }
        let (triage, drafts, idle, _) = self.projection_counts();
        format!(
            "{} 条可见  ·  待分诊 {triage}  ·  草稿 {drafts}  ·  闲置树 {idle}",
            self.entries.len(),
        )
    }
}

impl WorkspacePreview {
    /// 在后台线程异步重算需求板三层产物缓存与摘要，避免 UI 线程阻塞；回填前核对工作区与代次。
    fn refresh_board_summaries_async(&mut self, cx: &mut Context<Self>) {
        let Some(b) = &self.board else {
            return;
        };
        let ws_key = b.data.book.workspace;
        let db = self.workspace_db().ok();
        let mut tmp_snap = Snapshot {
            vault: b.data.vault.clone(),
            shelf: b.data.shelf.clone(),
            approved: b.data.approved.clone(),
            book: b.data.book.clone(),
            worktree_reqs: b.data.worktree_reqs.clone(),
            template_worktrees: b.data.template_worktrees.clone(),
            worktrees_scanned: b.data.worktrees_scanned,
            live_worktrees: b.data.live_worktrees.clone(),
            summaries: BTreeMap::new(),
            handoff_cache: BTreeMap::new(),
            original_cache: BTreeMap::new(),
            artifacts_cache: BTreeMap::new(),
            spec_versions_cache: BTreeMap::new(),
            handoff_state_cache: BTreeMap::new(),
            handoff_staleness_cache: BTreeMap::new(),
            checkpoints_cache: BTreeMap::new(),
            recovery_cache: BTreeMap::new(),
            require_manual_approval: b.data.require_manual_approval,
            approval_policy_source: b.data.approval_policy_source.clone(),
        };
        self.board_summary_seq = self.board_summary_seq.wrapping_add(1);
        let seq = self.board_summary_seq;
        let task = cx.background_spawn(async move {
            populate_summaries_and_caches(&mut tmp_snap, db.as_ref());
            PopulatedCaches {
                summaries: tmp_snap.summaries,
                handoff_cache: tmp_snap.handoff_cache,
                original_cache: tmp_snap.original_cache,
                artifacts_cache: tmp_snap.artifacts_cache,
                spec_versions_cache: tmp_snap.spec_versions_cache,
                handoff_state_cache: tmp_snap.handoff_state_cache,
                handoff_staleness_cache: tmp_snap.handoff_staleness_cache,
                checkpoints_cache: tmp_snap.checkpoints_cache,
                recovery_cache: tmp_snap.recovery_cache,
            }
        });
        cx.spawn(async move |owner, cx| {
            let caches = task.await;
            let _ = owner.update(cx, |v, cx| {
                if v.workspace_key() != Some(ws_key) || v.board_summary_seq != seq {
                    return;
                }
                if let Some(b) = &mut v.board {
                    b.data.summaries = caches.summaries;
                    b.data.handoff_cache = caches.handoff_cache;
                    b.data.original_cache = caches.original_cache;
                    b.data.artifacts_cache = caches.artifacts_cache;
                    b.data.spec_versions_cache = caches.spec_versions_cache;
                    b.data.handoff_state_cache = caches.handoff_state_cache;
                    b.data.handoff_staleness_cache = caches.handoff_staleness_cache;
                    b.data.checkpoints_cache = caches.checkpoints_cache;
                    b.data.recovery_cache = caches.recovery_cache;
                    b.update(cx);
                    let (triage, drafts, idle, active) = b.projection_counts();
                    v.runtime.sync_work_projection(triage, drafts, idle, active);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 草稿保护覆盖系统关窗、选择目录和切换客户。
    pub(super) fn editing_work(&self) -> bool {
        self.board.as_ref().is_some_and(|b| {
            b.form.is_some()
                || b.inline_editor.is_some()
                || matches!(b.review, Some(Review::Decide(_) | Review::Inspect(_)))
        })
    }

    /// 供全局命令中心一键新建需求。
    pub(in crate::preview) fn trigger_new_requirement(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_active_view(PrimaryView::Work, cx);
        if self.board.is_some() {
            if let Some(profile) = &self.session.profile {
                let ws_key = profile.workspace.key;
                self.edit_proposal(Proposal::new(ws_key), window, cx);
            }
        } else {
            self.read_work(true, window, cx);
        }
    }

    /// 供全局命令中心直达「待分诊」队列。
    pub(in crate::preview) fn open_work_triage(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_active_view(PrimaryView::Work, cx);
        if let Some(b) = &mut self.board {
            b.view_mode = WorkViewMode::Workbench;
            b.query.queue = WorkQueueFilter::Triage;
            b.update(cx);
            cx.notify();
        } else {
            self.pending_work_triage = true;
            self.read_work(false, window, cx);
        }
    }

    /// 从其他视图（如 Git 受管工作树、总览卡片）直达需求详情、审阅或分轨交付。
    pub(super) fn jump_to_work(
        &mut self,
        jump: WorkJump,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selection = None;
        self.policy = None;
        self.error = None;
        self.set_active_view(PrimaryView::Work, cx);
        if self.board.is_some() {
            self.apply_work_jump(jump, window, cx);
        } else {
            self.pending_work_jump = Some(jump);
            self.read_work(false, window, cx);
        }
        cx.notify();
    }

    /// 在需求文档库已加载的前提下执行跨视图定位与子页跳转。
    fn apply_work_jump(&mut self, jump: WorkJump, window: &mut Window, cx: &mut Context<Self>) {
        let Some(req_id) = jump.req_id else {
            self.focus_if_active(window, cx);
            return;
        };
        let found_repo = self.board.as_mut().and_then(|b| {
            if !b.select_id(&req_id, cx) {
                return None;
            }
            let repo = jump.repo.clone().or_else(|| {
                b.page()
                    .and_then(|p| p.document.project.as_ref())
                    .and_then(|proj| proj.repositories.first())
                    .map(|r| r.repo.clone())
            });
            Some(repo)
        });
        let Some(repo_opt) = found_repo else {
            self.receipt = Some(format!("本区文档库未登记需求 {req_id}，已切至需求页"));
            self.focus_if_active(window, cx);
            return;
        };
        match (jump.kind, repo_opt) {
            (WorkJumpKind::Delivery, Some(repo)) => {
                if self.switch_work_tab_only(WorkTab::Delivery, cx) {
                    self.open_delivery_tab(repo, delivery::DeliveryViewTab::Targets, window, cx);
                }
            }
            _ => {
                self.focus_if_active(window, cx);
            }
        }
    }

    /// 仅切换中栏五层页签（不触发懒加载写任务），供需要指定目标仓的跳转路径避免抢锁。
    pub(super) fn switch_work_tab_only(&mut self, tab: WorkTab, cx: &mut Context<Self>) -> bool {
        if self
            .board
            .as_ref()
            .is_some_and(|b| b.inline_editor.is_some())
            && tab != WorkTab::Spec
        {
            self.receipt = Some("请先保存或取消当前内联编辑".into());
            cx.notify();
            return false;
        }
        let Some(b) = &mut self.board else {
            return false;
        };
        b.active_tab = tab;
        b.view_mode = WorkViewMode::Workbench;
        cx.notify();
        true
    }

    /// 切换中栏五层工作面页签，按需懒加载对应面板数据。
    pub(super) fn switch_work_tab(
        &mut self,
        tab: WorkTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.switch_work_tab_only(tab, cx) {
            return;
        }
        let repo_opt = {
            let Some(b) = &mut self.board else { return };
            let first_repo = b
                .page()
                .and_then(|p| p.document.project.as_ref())
                .filter(|proj| proj.workflow == Workflow::Development && proj.closure.is_none())
                .and_then(|proj| proj.repositories.first())
                .map(|r| r.repo.clone());
            let need_trees = tab == WorkTab::Execution
                && b.changes.is_none()
                && !matches!(b.review, Some(Review::Trees(_)));
            let need_delivery = matches!(tab, WorkTab::Evidence | WorkTab::Delivery)
                && !matches!(b.review, Some(Review::Delivery(_)));
            let already_delivery = matches!(b.review, Some(Review::Delivery(_)));
            if need_trees {
                first_repo.map(|r| (0u8, r))
            } else if need_delivery || already_delivery {
                first_repo.map(|r| (if need_delivery { 1u8 } else { 2u8 }, r))
            } else {
                None
            }
        };
        match repo_opt {
            Some((0, repo)) => {
                if !self.busy() {
                    self.plan_tree(repo, false, None, window, cx);
                }
            }
            Some((1, repo)) => {
                if !self.busy() {
                    self.open_delivery_tab(
                        repo,
                        if tab == WorkTab::Evidence {
                            delivery::DeliveryViewTab::Validation
                        } else {
                            delivery::DeliveryViewTab::Targets
                        },
                        window,
                        cx,
                    );
                }
            }
            Some((2, _)) => {
                if let Some(Review::Delivery(p)) =
                    self.board.as_mut().and_then(|b| b.review.as_mut())
                {
                    p.set_view_tab(if tab == WorkTab::Evidence {
                        delivery::DeliveryViewTab::Validation
                    } else {
                        delivery::DeliveryViewTab::Targets
                    });
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    /// 统一执行由 `DoDChecklist::primary_action` 推导的顶部唯一主动作 CTA。
    pub(super) fn run_suggested_action(
        &mut self,
        action: SuggestedAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let first_repo = self
            .board
            .as_ref()
            .and_then(Board::page)
            .and_then(|p| p.document.project.as_ref())
            .and_then(|proj| proj.repositories.first())
            .map(|r| r.repo.clone());
        match action {
            SuggestedAction::ReviewPlanDraft | SuggestedAction::ConcludeInvestigation => {
                self.edit_current(w, cx);
            }
            SuggestedAction::InitiateProject => {
                if let (Some(b), Some(profile)) = (&self.board, &self.session.profile)
                    && let Some(wt_req) = b.worktree_req().cloned()
                {
                    let mut draft = Proposal::new(profile.workspace.key);
                    draft.id = wt_req.id;
                    draft.title = wt_req.title;
                    self.edit_proposal(draft, w, cx);
                } else {
                    self.edit_current(w, cx);
                }
            }
            SuggestedAction::CreateWorktree(repo) => {
                if let Some(r) = repo.or(first_repo)
                    && self.switch_work_tab_only(WorkTab::Execution, cx)
                {
                    self.plan_tree(r, false, None, w, cx);
                }
            }
            SuggestedAction::ClaimWorktree(repo) => {
                let wt = self.board.as_ref().and_then(|b| {
                    let id = b.active_req_id()?;
                    let s = b.summary(&id)?;
                    s.worktrees
                        .iter()
                        .find(|wt| wt.repo == repo && !wt.is_managed)
                        .cloned()
                });
                if let Some(w_live) = wt {
                    self.preview_claim_observed_tree(
                        w_live.repo,
                        PathBuf::from(w_live.path),
                        w_live.branch,
                        w,
                        cx,
                    );
                }
            }
            SuggestedAction::ReviewChanges(repo) => {
                if self.switch_work_tab_only(WorkTab::Execution, cx) {
                    self.open_changes(repo, None, None, w, cx);
                }
            }
            SuggestedAction::SubmitForReview => {
                if self.switch_work_tab_only(WorkTab::Evidence, cx)
                    && let Some(r) = first_repo
                {
                    self.open_delivery_tab(r, delivery::DeliveryViewTab::Validation, w, cx);
                }
            }
            SuggestedAction::RunVerification(repo)
            | SuggestedAction::RecordHumanAcceptance(repo) => {
                let target = (!repo.is_empty()).then_some(repo).or(first_repo);
                if self.switch_work_tab_only(WorkTab::Evidence, cx)
                    && let Some(r) = target
                {
                    self.open_delivery_tab(r, delivery::DeliveryViewTab::Validation, w, cx);
                }
            }
            SuggestedAction::CommitAndDeliver(repo) => {
                if self.switch_work_tab_only(WorkTab::Delivery, cx) {
                    self.open_delivery_tab(repo, delivery::DeliveryViewTab::Targets, w, cx);
                }
            }
            SuggestedAction::CleanupWorktree(repo) => {
                let wt = self.board.as_ref().and_then(|b| {
                    let id = b.active_req_id()?;
                    let s = b.summary(&id)?;
                    s.worktrees
                        .iter()
                        .find(|wt| wt.repo == repo && wt.is_idle_zero_diff)
                        .cloned()
                });
                if let Some(w_live) = wt {
                    if w_live.is_managed {
                        if self.switch_work_tab_only(WorkTab::Delivery, cx) {
                            self.open_delivery_tab(
                                w_live.repo,
                                delivery::DeliveryViewTab::Targets,
                                w,
                                cx,
                            );
                        }
                    } else {
                        self.preview_cleanup_observed_tree(
                            w_live.repo,
                            PathBuf::from(w_live.path),
                            w_live.branch,
                            w,
                            cx,
                        );
                    }
                }
            }
            SuggestedAction::ReopenRound => {
                if let Some(r) = first_repo
                    && self.switch_work_tab_only(WorkTab::Execution, cx)
                {
                    self.plan_tree(r, false, None, w, cx);
                }
            }
            SuggestedAction::InspectBlocker => {
                self.switch_work_tab(WorkTab::Evidence, w, cx);
            }
        }
    }

    /// 已有绑定恢复真实需求，无绑定只在点击新建时复用文档根确认窗口。
    pub(super) fn read_work(&mut self, new: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = &self.session.profile else {
            return;
        };
        if self.editing_work() {
            return;
        }
        let entry = profile.workspace.clone();
        let catalog = self.session.catalog.clone();
        let prof = profile.clone();
        let prev_shelf = self
            .cached_shelf
            .as_ref()
            .filter(|(k, _)| *k == entry.key)
            .map(|(_, s)| s.clone());
        self.watch.in_flight_work_seq = self.watch.received("work");
        self.watch.in_flight_local_work_gen = self.watch.pending_local_work_gen;
        self.run_read(
            Lane::Work,
            "读取需求",
            Some(format!("{}:{new}", entry.key.0)),
            window,
            cx,
            move |db, cancel| match db.inspect_vault(&entry)? {
                VaultStatus::Ready(vault) => load_with_worktrees(
                    vault,
                    new,
                    &db,
                    &catalog,
                    &prof,
                    prev_shelf.as_deref(),
                    &cancel,
                ),
                VaultStatus::Proposed(plan) if new => {
                    Ok(Response::Ask(plan, db.document_settings(entry.key)).outcome())
                }
                VaultStatus::Proposed(_) => Ok(Response::NoVault.outcome()),
            },
        );
    }

    /// 对当前批量勾选的轻量需求一次性写入新状态，跳过受管需求并仅刷新一次文档快照。
    pub(super) fn batch_set_work_state(
        &mut self,
        target: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((vault, ids)) = self.board.as_ref().map(|b| {
            (
                b.vault().clone(),
                b.selected_ids.iter().cloned().collect::<Vec<_>>(),
            )
        }) else {
            return;
        };
        if ids.is_empty() {
            return;
        }
        let label = gitspace_domain::documents::requirement_state_label(target);
        self.run("批量更新需求状态", None, window, cx, move |_| {
            let (shelf, summary) = vault.batch_set_requirement_state(&ids, target)?;
            let mut parts = vec![format!("已更新 {} 项为「{label}」", summary.updated.len())];
            if !summary.unchanged.is_empty() {
                parts.push(format!("{} 项未变化", summary.unchanged.len()));
            }
            if !summary.skipped_managed.is_empty() {
                parts.push(format!("跳过 {} 项受管需求", summary.skipped_managed.len()));
            }
            if !summary.failed.is_empty() {
                parts.push(format!("失败 {} 项", summary.failed.len()));
            }
            Ok(Response::BatchStateUpdated(Arc::new(shelf), parts.join(" · ")).outcome())
        });
    }

    /// 工作区结果统一还原焦点与列表。成功发布后先清掉旧确认计划再重新取主记录。
    pub(super) fn show_work(
        &mut self,
        response: Response,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match response {
            Response::Reopen(plan) => self.confirm_round(*plan, window, cx),
            Response::Prior(page) => self.prior_detail(&page, window, cx),
            Response::NoVault => {
                self.board = None;
                self.board_rev = self.board_rev.wrapping_add(1);
                let seq = std::mem::take(&mut self.watch.in_flight_work_seq);
                if seq > 0 {
                    self.watch.mark_applied_up_to("work", seq);
                }
                let local_gen = std::mem::take(&mut self.watch.in_flight_local_work_gen);
                if local_gen > 0 {
                    self.watch.mark_local_work_applied_up_to(local_gen);
                }
                if self.pending_work_jump.take().is_some() {
                    self.receipt =
                        Some("本区尚未初始化需求文档库，可在需求页新建或初始化。".into());
                }
            }
            Response::Ask(plan, path) => self.ask_vault(plan, path, true, window, cx),
            Response::Loaded(data, new) => {
                let workspace = data.book.workspace;
                if self.session.catalog.active != Some(workspace) {
                    return;
                }
                let mut b = if let Some(mut b) = self
                    .board
                    .take()
                    .filter(|b| b.data.book.workspace == workspace)
                {
                    let prev_wt = std::mem::take(&mut b.data.worktree_reqs);
                    let prev_tpl = std::mem::take(&mut b.data.template_worktrees);
                    let prev_live = std::mem::take(&mut b.data.live_worktrees);
                    let prev_sum = std::mem::take(&mut b.data.summaries);
                    let prev_rec = std::mem::take(&mut b.data.recovery_cache);
                    b.current = b.current.or_else(|| data.book.selected.clone());
                    b.data = data;
                    if !b.data.worktrees_scanned {
                        b.data.worktree_reqs = prev_wt;
                        b.data.template_worktrees = prev_tpl;
                        b.data.live_worktrees = prev_live;
                        if b.data.summaries.is_empty() {
                            b.data.summaries = prev_sum;
                        }
                        if b.data.recovery_cache.is_empty() {
                            b.data.recovery_cache = prev_rec;
                        }
                    }
                    b
                } else {
                    let search = cx.new(|cx| {
                        InputState::new(window, cx).placeholder("搜索编号、标题、标签或仓库…")
                    });
                    let events = cx.subscribe(&search, |view, source, event: &InputEvent, cx| {
                        if let Some(board) = &mut view.board
                            && board.search == source
                            && matches!(event, InputEvent::Change)
                        {
                            board.update(cx);
                            cx.notify();
                        }
                    });
                    let panes = cx.new(|_| ResizableState::default());
                    let sizing = cx.observe(&panes, |_, _, cx| cx.notify());
                    Board {
                        current: data.book.selected.clone(),
                        selected_worktree: None,
                        data,
                        search,
                        _changes: events,
                        scroll: UniformListScrollHandle::new(),
                        panes,
                        list_focus: cx.focus_handle(),
                        _sizing: sizing,
                        query: WorkQuery::default(),
                        view_mode: WorkViewMode::Workbench,
                        active_tab: WorkTab::Spec,
                        spec_doc_tab: SpecDocTab::Primary,
                        sidebar_collapsed: false,
                        available_tags: vec![],
                        available_repos: vec![],
                        available_years: vec![],
                        entries: vec![],
                        folded_dirs: BTreeSet::new(),
                        tree_rows: vec![],
                        batch_mode: false,
                        selected_ids: BTreeSet::new(),
                        last_selected_id: None,
                        form: None,
                        inline_editor: None,
                        inline_saving: false,
                        show_workspace_meta: false,
                        show_dod_details: false,
                        show_spec_versions: false,
                        spec_diff_pair: None,
                        show_handoff_l2: false,
                        spec_ver_editor: None,
                        expanded_rounds: BTreeSet::new(),
                        review: None,
                        changes: None,
                        delivery_error: None,
                        md_cache: std::cell::RefCell::new(super::documents::DocLru::new(
                            16,
                            4 * 1024 * 1024,
                        )),
                        active_md: std::cell::RefCell::new(None),
                        repo: 0,
                        pick_seq: 0,
                        _pick_save: None,
                    }
                };
                b.update(cx);
                let doc_count = b.data.shelf.library.pages.len();
                let req_count = b.requirement_counts().total_requirements;
                self.shelf_seq = self.shelf_seq.wrapping_add(1);
                self.board_shelf_seq = self.shelf_seq;
                self.cached_shelf = Some((workspace, b.data.shelf.clone()));
                let work_seq = std::mem::take(&mut self.watch.in_flight_work_seq);
                if work_seq > 0 {
                    self.watch.mark_applied_up_to("work", work_seq);
                }
                let local_gen = std::mem::take(&mut self.watch.in_flight_local_work_gen);
                if local_gen > 0 {
                    self.watch.mark_local_work_applied_up_to(local_gen);
                }
                let (triage, drafts, idle, active) = b.projection_counts();
                self.runtime
                    .sync_work_projection(triage, drafts, idle, active);
                self.runtime.publish(runtime::DomainEvent::DocVaultUpdated {
                    doc_count,
                    req_count,
                });
                self.board = Some(b);
                self.board_summary_seq = self.board_summary_seq.wrapping_add(1);
                self.rebind_anchor_watcher_if_docs_changed(window, cx);
                self.board_rev = self.board_rev.wrapping_add(1);
                if new {
                    self.pending_work_triage = false;
                    self.edit_proposal(Proposal::new(workspace), window, cx)
                } else if let Some(jump) = self.pending_work_jump.take() {
                    self.pending_work_triage = false;
                    self.apply_work_jump(jump, window, cx);
                } else if std::mem::take(&mut self.pending_work_triage) {
                    if let Some(b) = &mut self.board {
                        b.view_mode = WorkViewMode::Workbench;
                        b.query.queue = WorkQueueFilter::Triage;
                        b.update(cx);
                    }
                    cx.notify();
                }
            }
            Response::Changed(book, close) => {
                let mut need_refresh = false;
                if let Some(b) = &mut self.board {
                    let changed = b.form.is_some();
                    b.form = None;
                    b.review = None;
                    b.delivery_error = None;
                    b.current = book.selected.clone();
                    b.data.book = book;
                    if changed {
                        b.query.queue = WorkQueueFilter::All;
                        b.query.clear_extra_filters();
                        b.search
                            .update(cx, |input, cx| input.set_value("", window, cx));
                    }
                    b.update(cx);
                    let (triage, drafts, idle, active) = b.projection_counts();
                    self.runtime
                        .sync_work_projection(triage, drafts, idle, active);
                    need_refresh = true;
                }
                if need_refresh {
                    self.refresh_board_summaries_async(cx);
                }
                if close {
                    self.finish_saved_close(true, window, cx)
                } else {
                    self.focus_if_active(window, cx)
                }
            }
            Response::Verify(plan) => self.confirm_jobs(None, *plan, window, cx),
            Response::DeliveryPlan(plan) => self.confirm_delivery(*plan, window, cx),
            Response::DeliveryBlocked(req_id, err, recovery) => {
                if let Some(b) = &mut self.board {
                    b.review = None;
                    b.delivery_error = Some((req_id.clone(), err));
                    if !recovery.is_empty() {
                        b.data.recovery_cache.insert(req_id, recovery);
                    }
                    cx.notify();
                }
                self.focus_if_active(window, cx);
            }
            Response::Delivered(snapshot, panel, message) => {
                let mut need_refresh = false;
                if let Some(b) = &mut self.board {
                    if b.data.book.workspace != snapshot.book.workspace {
                        return;
                    }
                    let prev_wt = std::mem::take(&mut b.data.worktree_reqs);
                    let prev_tpl = std::mem::take(&mut b.data.template_worktrees);
                    let prev_live = std::mem::take(&mut b.data.live_worktrees);
                    let prev_rec = std::mem::take(&mut b.data.recovery_cache);
                    b.data = snapshot;
                    if !b.data.worktrees_scanned {
                        b.data.worktree_reqs = prev_wt;
                        b.data.template_worktrees = prev_tpl;
                        b.data.live_worktrees = prev_live;
                        if b.data.recovery_cache.is_empty() {
                            b.data.recovery_cache = prev_rec;
                        }
                    }
                    b.review = panel.map(Review::Delivery);
                    b.delivery_error = None;
                    b.update(cx);
                    self.shelf_seq = self.shelf_seq.wrapping_add(1);
                    self.board_shelf_seq = self.shelf_seq;
                    let (triage, drafts, idle, active) = b.projection_counts();
                    self.runtime
                        .sync_work_projection(triage, drafts, idle, active);
                    need_refresh = true;
                }
                if need_refresh {
                    self.refresh_board_summaries_async(cx);
                }
                self.receipt = Some(message);
                self.focus_if_active(window, cx)
            }
            Response::BatchStateUpdated(shelf, message) => {
                let mut need_refresh = false;
                if let Some(b) = &mut self.board {
                    let workspace = b.data.book.workspace;
                    b.data.shelf = shelf.clone();
                    b.selected_ids.clear();
                    b.last_selected_id = None;
                    b.batch_mode = false;
                    b.update(cx);
                    let doc_count = shelf.library.pages.len();
                    let req_count = b.requirement_counts().total_requirements;
                    self.shelf_seq = self.shelf_seq.wrapping_add(1);
                    self.board_shelf_seq = self.shelf_seq;
                    self.cached_shelf = Some((workspace, shelf));
                    let (triage, drafts, idle, active) = b.projection_counts();
                    self.runtime
                        .sync_work_projection(triage, drafts, idle, active);
                    self.runtime.publish(runtime::DomainEvent::DocVaultUpdated {
                        doc_count,
                        req_count,
                    });
                    if let Some(d) = &mut self.desk
                        && d.opened.vault.workspace() == workspace
                    {
                        d.opened.shelf = b.data.shelf.clone();
                        self.desk_shelf_seq = self.shelf_seq;
                        d.filter(cx);
                    }
                    need_refresh = true;
                }
                self.board_rev = self.board_rev.wrapping_add(1);
                if need_refresh {
                    self.refresh_board_summaries_async(cx);
                }
                self.receipt = Some(message);
                self.focus_if_active(window, cx)
            }
            Response::Changes(result) => {
                if let Some(b) = &mut self.board {
                    b.changes = Some(changes::Panel::new(*result, window, cx));
                    b.active_tab = WorkTab::Execution;
                }
                self.focus_if_active(window, cx);
            }
            Response::Review(plan) => {
                let mut should_reload_board = false;
                if let Some(b) = &mut self.board {
                    if let Review::Trees(ref panel) = plan {
                        b.active_tab = WorkTab::Execution;
                        b.changes = None;
                        should_reload_board = panel.applied_ok();
                    }
                    if matches!(plan, Review::Delivery(_)) {
                        b.delivery_error = None;
                    }
                    b.review = Some(plan);
                    b.repo = 0;
                }
                if should_reload_board {
                    self.read_work(false, window, cx);
                }
                self.focus_if_active(window, cx);
            }
            Response::Published(id, warning) => {
                self.board = None;
                self.board_rev = self.board_rev.wrapping_add(1);
                self.focus_if_active(window, cx);
                self.read_work(false, window, cx);
                self.flush_pending_refreshes(window, cx);
                let message = warning.map_or_else(
                    || format!("需求 {id} 已保存"),
                    |e| format!("需求 {id} 已保存，草稿列表未更新 · {e}"),
                );
                self.receipt = Some(message);
            }
        }
    }

    /// 仅经过登记的工作区能建立编辑会话。
    fn edit_proposal(&mut self, draft: Proposal, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() || self.editing_work() {
            return;
        }
        let (Some(b), Some(profile)) = (&mut self.board, &self.session.profile) else {
            return;
        };
        if draft.workspace != profile.workspace.key {
            return;
        }
        match Form::new(draft, profile, window, cx) {
            Ok(form) => {
                if form.draft.action == Action::Create {
                    form.title.read(cx).focus_handle(cx).focus(window, cx)
                } else if form.draft.action == Action::Conclude {
                    form.body.read(cx).focus_handle(cx).focus(window, cx)
                } else {
                    window.focus(&self.focus, cx)
                }
                b.form = Some(form);
                b.inline_editor = None;
                b.view_mode = WorkViewMode::Workbench;
                self.error = None;
                self.receipt = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        cx.notify();
    }

    /// 对已有主记录只能采用原文或提交有证据的只读结案。
    fn edit_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = &self.board else { return };
        let draft = if let Some(draft) = b.draft() {
            Ok(draft.clone())
        } else if let Some(page) = b.page() {
            if let Some(existing) = b
                .data
                .book
                .drafts
                .values()
                .find(|d| d.action == Action::Adopt && d.id == page.document.key.id)
                .cloned()
            {
                let mut refreshed = existing;
                refreshed.base = Some(page.version.clone());
                Ok(refreshed)
            } else {
                Proposal::from_page(page)
            }
        } else {
            return;
        };
        match draft {
            Ok(draft) => self.edit_proposal(draft, window, cx),
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify()
            }
        }
    }

    /// 驳回（删除）指定需求的待审 AI/立项草案（保留需求文档本身不变）。
    pub(super) fn reject_adopt_draft(
        &mut self,
        token: gitspace_application::review::Uuid,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(b) = &self.board else { return };
        let mut book = b.data.book.clone();
        book.drafts.remove(&token);
        if book.selected == Some(Focus::Draft(token)) {
            book.selected = None;
        }
        self.change_book(book, false, w, cx);
    }

    /// 开启 `需求.md` 正文内联轻编辑。
    pub(super) fn start_edit_primary_body(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.board.as_ref().and_then(Board::page).cloned() else {
            return;
        };
        if page.document.project.is_some() && page.document.state.as_deref() == Some("done") {
            self.receipt = Some("已完成受管轮次已冻结，不可直接编辑正文".into());
            cx.notify();
            return;
        }
        let body_text = page.body().to_owned();
        let editor = cx.new(|cx| TextareaState::new(w, cx).rows(14).default_value(body_text));
        editor.read(cx).focus_handle(cx).focus(w, cx);
        if let Some(b) = &mut self.board {
            b.inline_editor = Some(InlineBodyEditor::PrimaryBody { page, editor });
            b.spec_doc_tab = SpecDocTab::Primary;
        }
        cx.notify();
    }

    /// 条件保存内联编辑的 `需求.md` 正文（复用 `save_document` 端口）。
    pub(super) fn save_inline_primary_body(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some((page, body)) = self.board.as_ref().and_then(|b| {
            if b.inline_saving {
                return None;
            }
            match &b.inline_editor {
                Some(InlineBodyEditor::PrimaryBody { page, editor }) => {
                    Some((page.clone(), editor.read(cx).value().to_string()))
                }
                _ => None,
            }
        }) else {
            return;
        };
        let Some(b) = &mut self.board else { return };
        b.inline_saving = true;
        let vault = b.data.vault.clone();
        let expected_ws = page.document.key.workspace;
        self.inline_op_seq = self.inline_op_seq.wrapping_add(1).max(1);
        let op_seq = self.inline_op_seq;
        let changes = DocChanges {
            title: None,
            body: Some(body),
        };
        cx.notify();
        let task = cx.background_spawn(async move { save_document(&vault, page, &changes) });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(expected_ws) || v.inline_op_seq != op_seq {
                        return;
                    }
                    if let Some(b) = &mut v.board {
                        b.inline_saving = false;
                    }
                    match res {
                        Ok(_) => {
                            if let Some(b) = &mut v.board {
                                b.inline_editor = None;
                            }
                            v.error = None;
                            v.receipt = Some("已保存需求正文".into());
                            v.desk = None;
                            v.read_work(false, w, cx);
                            v.flush_pending_refreshes(w, cx);
                        }
                        Err(SaveError::Conflict(_)) => {
                            v.error = Some("需求文档在外部已变更，请刷新后再保存".into());
                        }
                        Err(SaveError::Refused(e)) => {
                            v.error = Some(format!("保存需求正文失败 · {e}"));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 开启 `handoff.md` 五段紧凑表单内联编辑。
    pub(super) fn start_edit_handoff(
        &mut self,
        req_id: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing_opt = self
            .board
            .as_ref()
            .and_then(|b| b.cached_handoff(&req_id).map(str::to_owned));
        let existing = existing_opt.as_deref().unwrap_or("");
        let goal_val = parse_handoff_section(existing, "目标");
        let goal = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("当前目标与范围（必填）")
                .default_value(goal_val)
        });
        let mk_area = |section: &str,
                       hint: &'static str,
                       rows: usize,
                       w: &mut Window,
                       cx: &mut Context<Self>| {
            let val = parse_handoff_section(existing, section);
            cx.new(|cx| {
                TextareaState::new(w, cx)
                    .rows(rows)
                    .placeholder(hint)
                    .default_value(val)
            })
        };
        let completed = mk_area("已完成", "每行一条已完成要点", 3, w, cx);
        let decisions = mk_area("关键决策", "每行一条已敲定决策", 2, w, cx);
        let blockers = mk_area("阻塞与风险", "每行一条阻塞或未决风险", 2, w, cx);
        let next_actions = mk_area("下一步", "每行一条可执行动作", 2, w, cx);
        let evidence_refs = mk_area("证据引用", "每行一条文件/提交/测试引用", 2, w, cx);
        goal.read(cx).focus_handle(cx).focus(w, cx);
        if let Some(b) = &mut self.board {
            b.inline_editor = Some(InlineBodyEditor::HandoffForm {
                req_id,
                expected_before: existing_opt,
                goal,
                completed,
                decisions,
                blockers,
                next_actions,
                evidence_refs,
            });
            b.spec_doc_tab = SpecDocTab::Handoff;
        }
        cx.notify();
    }

    /// 覆盖压缩写入五段 `handoff.md`（带乐观冲突保护，硬上限 120 行）。
    pub(super) fn save_inline_handoff(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let split_lines = |raw: String| -> Vec<String> {
            raw.lines()
                .map(|l| l.trim().trim_start_matches("- ").trim().to_owned())
                .filter(|l| !l.is_empty())
                .collect()
        };
        let Some((req_id, expected_before, digest)) = self.board.as_ref().and_then(|b| {
            if b.inline_saving {
                return None;
            }
            match &b.inline_editor {
                Some(InlineBodyEditor::HandoffForm {
                    req_id,
                    expected_before,
                    goal,
                    completed,
                    decisions,
                    blockers,
                    next_actions,
                    evidence_refs,
                }) => Some((
                    req_id.clone(),
                    expected_before.clone(),
                    HandoffDigest {
                        req_id: req_id.clone(),
                        updated_at: String::new(),
                        goal: goal.read(cx).value().trim().to_owned(),
                        completed: split_lines(completed.read(cx).value().to_string()),
                        decisions: split_lines(decisions.read(cx).value().to_string()),
                        blockers_or_risks: split_lines(blockers.read(cx).value().to_string()),
                        next_actions: split_lines(next_actions.read(cx).value().to_string()),
                        evidence_refs: split_lines(evidence_refs.read(cx).value().to_string()),
                    },
                )),
                _ => None,
            }
        }) else {
            return;
        };
        if digest.goal.is_empty() {
            self.error = Some("请填写 Handoff 当前目标与范围".into());
            cx.notify();
            return;
        }
        let Some(b) = &mut self.board else { return };
        let Some(ws_ref) = self.session.profile.as_ref().map(|p| p.workspace.clone()) else {
            return;
        };
        let registry = match self.registry.clone() {
            Ok(r) => r,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        b.inline_saving = true;
        let expected_ws = ws_ref.key;
        self.inline_op_seq = self.inline_op_seq.wrapping_add(1).max(1);
        let op_seq = self.inline_op_seq;
        let expected_version = expected_before
            .as_deref()
            .map(|s| gitspace_application::sha256_hex(s.as_bytes()));
        let req_v2 = gitspace_workspace::HandoffCompactV2Request {
            digest,
            expected_version,
            ..Default::default()
        };
        cx.notify();
        let task = cx.background_spawn(async move {
            let saved = registry.compact_requirement_handoff_v2(&ws_ref, &req_id, &req_v2)?;
            let sig_seq = registry
                .emit_refresh_signal_with_paths(
                    ws_ref.key,
                    &["work", "documents"],
                    None,
                    Some("desktop_handoff"),
                    &[],
                )
                .ok()
                .map(|s| s.seq);
            Ok::<_, io::Error>((saved, sig_seq))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(expected_ws) || v.inline_op_seq != op_seq {
                        return;
                    }
                    if let Some(b) = &mut v.board {
                        b.inline_saving = false;
                    }
                    match res {
                        Ok((_, sig_seq)) => {
                            if let Some(seq) = sig_seq {
                                v.watch.note_self_signal_seq(seq, &["work", "documents"]);
                            }
                            if let Some(b) = &mut v.board {
                                b.inline_editor = None;
                            }
                            v.error = None;
                            v.receipt = Some("已更新滚动 Handoff 摘要与状态锚点".into());
                            v.desk = None;
                            v.read_work(false, w, cx);
                            v.flush_pending_refreshes(w, cx);
                        }
                        Err(e) => {
                            v.error = Some(format!("写入 handoff.md 失败 · {e}"));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 从当前工作树变更、有效规则与已否决方案自动预填五段 `handoff.md` 编辑表单。
    pub(super) fn prefill_inline_handoff(
        &mut self,
        req_id: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ws_ref) = self.session.profile.as_ref().map(|p| p.workspace.clone()) else {
            return;
        };
        let registry = match self.registry.clone() {
            Ok(r) => r,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        let expected_ws = ws_ref.key;
        self.inline_op_seq = self.inline_op_seq.wrapping_add(1).max(1);
        let op_seq = self.inline_op_seq;
        let task =
            cx.background_spawn(async move { registry.prefill_handoff_state(&ws_ref, &req_id) });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(expected_ws) || v.inline_op_seq != op_seq {
                        return;
                    }
                    match res {
                        Ok(st) => {
                            let existing_opt = v
                                .board
                                .as_ref()
                                .and_then(|b| b.cached_handoff(&st.req_id).map(str::to_owned));
                            let goal_val = if st.goal.is_empty() {
                                existing_opt
                                    .as_deref()
                                    .map(|raw| parse_handoff_section(raw, "目标"))
                                    .unwrap_or_default()
                            } else {
                                st.goal.clone()
                            };
                            let mk = |items: &[String],
                                      hint: &'static str,
                                      rows: usize,
                                      w: &mut Window,
                                      cx: &mut Context<Self>| {
                                let joined = items.join("\n");
                                cx.new(|cx| {
                                    TextareaState::new(w, cx)
                                        .rows(rows)
                                        .placeholder(hint)
                                        .default_value(joined)
                                })
                            };
                            let goal = cx.new(|cx| {
                                InputState::new(w, cx)
                                    .placeholder("当前目标与范围（必填）")
                                    .default_value(goal_val)
                            });
                            let completed = mk(&st.completed, "每行一条已完成要点", 3, w, cx);
                            let decisions = mk(&st.decisions, "每行一条已敲定决策", 2, w, cx);
                            let blockers =
                                mk(&st.blockers_or_risks, "每行一条阻塞或风险", 2, w, cx);
                            let next_actions = mk(&st.next_actions, "每行一条可执行动作", 2, w, cx);
                            let mut refs = st.evidence_refs.clone();
                            for a in &st.repos {
                                if let Some(cr) = a.coding_round {
                                    refs.push(format!("{} 检查点 CP #{cr}", a.repo));
                                }
                            }
                            let evidence_refs = mk(&refs, "每行一条文件/提交/检查点引用", 2, w, cx);
                            if let Some(b) = &mut v.board {
                                b.inline_editor = Some(InlineBodyEditor::HandoffForm {
                                    req_id: st.req_id,
                                    expected_before: existing_opt,
                                    goal,
                                    completed,
                                    decisions,
                                    blockers,
                                    next_actions,
                                    evidence_refs,
                                });
                                b.spec_doc_tab = SpecDocTab::Handoff;
                            }
                            v.receipt = Some("已从当前工作树与有效规则自动预填交接草稿".into());
                        }
                        Err(e) => {
                            v.error = Some(format!("自动预填交接失败 · {e}"));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 打开内联「记录需求业务变更」表单（严禁覆写 `原始需求.md`）。
    pub(super) fn start_record_spec_version(
        &mut self,
        req_id: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let summary = cx.new(|cx| InputState::new(w, cx).placeholder("本版变更概要（必填）"));
        let reason = cx.new(|cx| InputState::new(w, cx).placeholder("变更原因（可选）"));
        let item_summary =
            cx.new(|cx| InputState::new(w, cx).placeholder("具体规则条目内容（可选）"));
        summary.read(cx).focus_handle(cx).focus(w, cx);
        if let Some(b) = &mut self.board {
            b.show_spec_versions = true;
            b.spec_ver_editor = Some(SpecVersionInlineForm {
                req_id,
                summary,
                reason,
                item_summary,
                item_kind: gitspace_domain::spec_versions::ChangeKind::Modified,
            });
        }
        cx.notify();
    }

    /// 保存一条新的需求业务版本记录（不改写 `原始需求.md`）。
    pub(super) fn save_record_spec_version(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(ws_ref) = self.session.profile.as_ref().map(|p| p.workspace.clone()) else {
            return;
        };
        let Some((req_id, summary, reason, item_summary, item_kind)) =
            self.board.as_ref().and_then(|b| {
                let f = b.spec_ver_editor.as_ref()?;
                Some((
                    f.req_id.clone(),
                    f.summary.read(cx).value().trim().to_owned(),
                    f.reason.read(cx).value().trim().to_owned(),
                    f.item_summary.read(cx).value().trim().to_owned(),
                    f.item_kind,
                ))
            })
        else {
            return;
        };
        if summary.is_empty() {
            self.error = Some("请填写需求变更概要".into());
            cx.notify();
            return;
        }
        let status = match item_kind {
            gitspace_domain::spec_versions::ChangeKind::Cancelled => {
                gitspace_domain::spec_versions::RequirementItemStatus::Cancelled
            }
            gitspace_domain::spec_versions::ChangeKind::Superseded => {
                gitspace_domain::spec_versions::RequirementItemStatus::Superseded
            }
            gitspace_domain::spec_versions::ChangeKind::RejectedOption => {
                gitspace_domain::spec_versions::RequirementItemStatus::Rejected
            }
            _ => gitspace_domain::spec_versions::RequirementItemStatus::Active,
        };
        let changes = if item_summary.is_empty() {
            Vec::new()
        } else {
            vec![gitspace_domain::spec_versions::SpecChangeItem {
                item_id: String::new(),
                kind: item_kind,
                status,
                summary: item_summary,
                previous_summary: None,
                reason: reason.clone(),
                impact_repos: Vec::new(),
                impact_acceptance: Vec::new(),
                replaced_item_id: None,
            }]
        };
        let req = gitspace_application::spec_versions::RecordSpecVersionRequest {
            req_id,
            source: gitspace_domain::spec_versions::ChangeSource::Human,
            summary,
            reason,
            coding_round: None,
            changes,
        };
        let registry = match self.registry.clone() {
            Ok(r) => r,
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                return;
            }
        };
        let expected_ws = ws_ref.key;
        self.inline_op_seq = self.inline_op_seq.wrapping_add(1).max(1);
        let op_seq = self.inline_op_seq;
        let task = cx.background_spawn(async move {
            let rec = registry.record_spec_version(&ws_ref, &req)?;
            let sig_seq = registry
                .emit_refresh_signal_with_paths(
                    ws_ref.key,
                    &["work", "documents"],
                    None,
                    Some("desktop_spec_version"),
                    &[],
                )
                .ok()
                .map(|s| s.seq);
            Ok::<_, io::Error>((rec, sig_seq))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(expected_ws) || v.inline_op_seq != op_seq {
                        return;
                    }
                    match res {
                        Ok((rec, sig_seq)) => {
                            if let Some(seq) = sig_seq {
                                v.watch.note_self_signal_seq(seq, &["work", "documents"]);
                            }
                            if let Some(b) = &mut v.board {
                                b.spec_ver_editor = None;
                            }
                            v.error = None;
                            v.receipt = Some(format!("已记录需求业务版本 v{}", rec.spec_version));
                            v.read_work(false, w, cx);
                        }
                        Err(e) => {
                            v.error = Some(format!("记录需求业务版本失败 · {e}"));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 保存选择和草稿均采用相同用户数据版本。关窗请求等待回读成功才真正关闭。
    fn change_book(
        &mut self,
        book: Notebook,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(b) = &mut self.board else { return };
        b.pick_seq = b.pick_seq.saturating_add(1);
        b._pick_save = None;
        let vault = b.data.vault.clone();
        self.run("保存草稿与位置", None, window, cx, move |_| {
            Ok(Response::Changed(vault.save_notebook(book)?, close).outcome())
        });
    }

    /// 草稿可包含尚未写完的差量，不会在恢复时自动确认。
    pub(super) fn save_work_draft(
        &mut self,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(b) = &self.board else { return };
        let Some(form) = &b.form else {
            if close {
                self.finish_saved_close(true, window, cx);
            }
            return;
        };
        let mut book = b.data.book.clone();
        book.keep(form.capture(cx));
        self.change_book(book, close, window, cx);
    }

    /// 放弃动作只移除该份用户草稿，原始需求和其他草稿不受影响。
    fn discard_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = &self.board else { return };
        let Some(form) = &b.form else { return };
        let mut book = b.data.book.clone();
        book.drafts.remove(&form.draft.token);
        if book.selected == Some(Focus::Draft(form.draft.token)) {
            book.selected = None;
        }
        self.change_book(book, false, window, cx);
    }

    /// 非阻塞切换需求：内存立即响应与重绘，500ms 代际防抖后台静默持久化 `book.selected`。
    pub(super) fn pick_work(
        &mut self,
        entry: ItemFocus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() || self.editing_work() {
            return;
        }
        let Some(b) = &mut self.board else { return };
        let switching = b.active_focus().as_ref() != Some(&entry);
        match entry {
            ItemFocus::Worktree(id) => {
                b.pick_seq = b.pick_seq.saturating_add(1);
                b._pick_save = None;
                b.current = None;
                b.selected_worktree = Some(id);
                b.form = None;
                b.inline_editor = None;
                b.review = None;
                b.changes = None;
                b.delivery_error = None;
                b.active_tab = WorkTab::Spec;
                b.locate();
                cx.notify();
            }
            ItemFocus::Saved(focus) => {
                b.selected_worktree = None;
                b.current = Some(focus.clone());
                if switching {
                    b.form = None;
                    b.inline_editor = None;
                    b.review = None;
                    b.changes = None;
                    b.delivery_error = None;
                    b.active_tab = WorkTab::Spec;
                }
                b.pick_seq = b.pick_seq.saturating_add(1);
                let my_seq = b.pick_seq;
                let vault = b.data.vault.clone();
                let focus_save = focus.clone();
                let ticket = self.ticket;
                let task = cx.spawn_in(window, async move |owner, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(500))
                        .await;
                    let book_opt = cx
                        .update(|_, cx| {
                            owner
                                .update(cx, |v, _| {
                                    if v.ticket != ticket || v.busy() {
                                        return None;
                                    }
                                    let b = v.board.as_ref()?;
                                    if b.pick_seq != my_seq {
                                        return None;
                                    }
                                    let mut latest = b.data.book.clone();
                                    latest.selected = Some(focus_save.clone());
                                    Some(latest)
                                })
                                .ok()
                                .flatten()
                        })
                        .ok()
                        .flatten();
                    let Some(book) = book_opt else {
                        return;
                    };
                    let _ = cx.update(|_, cx| {
                        let _ = owner.update(cx, |v, _| {
                            v.watch.note_self_work_draft_write();
                        });
                    });
                    let bg = cx.background_spawn(async move { vault.save_notebook(book) });
                    let saved = bg.await;
                    let _ = cx.update(|_, cx| {
                        let _ = owner.update(cx, |v, _| {
                            if v.ticket == ticket
                                && let Ok(next_book) = saved
                                && let Some(b) = &mut v.board
                                && b.data.book.workspace == next_book.workspace
                            {
                                b.data.book.revision = next_book.revision;
                                b.data.book.selected = next_book.selected;
                            }
                        });
                    });
                });
                b._pick_save = Some(task);
                // 若点选了此前跳过预读的历史 `done` 需求，后台按需懒加载原始需求与交接摘要。
                if let Focus::Page(req_id, _) = &focus
                    && let Some(art) = b.data.artifacts_cache.get(req_id).cloned()
                {
                    let need_orig = art.has_original && !b.data.original_cache.contains_key(req_id);
                    let need_handoff =
                        art.has_handoff && !b.data.handoff_cache.contains_key(req_id);
                    if need_orig || need_handoff {
                        let req_id_bg = req_id.clone();
                        let req_dir_bg = art.req_dir.clone();
                        let req_dir_rel = b
                            .data
                            .shelf
                            .library
                            .pages
                            .get(req_id)
                            .and_then(|p| p.path.parent().map(Path::to_path_buf));
                        let vault_bg = b.data.vault.clone();
                        let bg_load = cx.background_spawn(async move {
                            let orig = if need_orig {
                                Some(
                                    read_original_capped_with_digest(&req_dir_bg)
                                        .and_then(|(p, _)| p),
                                )
                            } else {
                                None
                            };
                            let handoff = if need_handoff {
                                let text = if let Some(rel) = req_dir_rel.as_deref() {
                                    vault_bg
                                        .read_requirement_handoff_at(&req_id_bg, rel)
                                        .ok()
                                        .flatten()
                                } else {
                                    vault_bg.read_requirement_handoff(&req_id_bg).ok().flatten()
                                };
                                Some(text)
                            } else {
                                None
                            };
                            (req_id_bg, orig, handoff)
                        });
                        cx.spawn(async move |owner, cx| {
                            let (rid, orig, handoff) = bg_load.await;
                            let _ = owner.update(cx, |v, cx| {
                                if v.ticket == ticket
                                    && let Some(b) = &mut v.board
                                {
                                    if let Some(o) = orig {
                                        b.data.original_cache.insert(rid.clone(), o);
                                    }
                                    if let Some(h) = handoff {
                                        b.data.handoff_cache.insert(rid, h);
                                    }
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    }
                }
                b.locate();
                cx.notify();
            }
        }
    }

    /// 键盘优先导航：忽略带修饰键的组合键；按可见 `tree_rows` 顺序上下移动。
    pub(super) fn navigate_work(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = event.keystroke.modifiers;
        if mods.platform || mods.control || mods.alt {
            return;
        }
        let key = event.keystroke.key.as_str();
        if self
            .board
            .as_ref()
            .is_some_and(|b| b.active_tab == WorkTab::Execution)
            && self.change_panel().is_some()
            && !self.busy()
            && !window.has_active_dialog(cx)
        {
            return self.navigate_changes(key, window, cx);
        }
        if self.busy() || self.editing_work() || window.has_active_dialog(cx) {
            return;
        }
        match key {
            "1" => return self.switch_work_tab(WorkTab::Spec, window, cx),
            "2" => return self.switch_work_tab(WorkTab::Execution, window, cx),
            "3" => return self.switch_work_tab(WorkTab::Evidence, window, cx),
            "4" => return self.switch_work_tab(WorkTab::Delivery, window, cx),
            "5" => return self.switch_work_tab(WorkTab::Rounds, window, cx),
            "n" => return self.trigger_new_requirement(window, cx),
            _ => {}
        }
        let Some(b) = &self.board else { return };
        let visible_indices: Vec<usize> = b
            .tree_rows
            .iter()
            .filter_map(|r| match r {
                WorkTreeRow::Item { entry_idx, .. } => Some(*entry_idx),
                WorkTreeRow::Dir { .. } => None,
            })
            .collect();
        let cur = b.active_focus();
        let Some(pos) = visible_indices.iter().position(|idx| {
            b.entries
                .get(*idx)
                .is_some_and(|r| Some(&r.focus) == cur.as_ref())
        }) else {
            return;
        };
        let next = match key {
            "up" | "k" => pos.saturating_sub(1),
            "down" | "j" => pos + 1,
            "enter" => return self.edit_current(window, cx),
            _ => return,
        };
        if let Some(&entry_idx) = visible_indices.get(next)
            && let Some(entry) = b.entries.get(entry_idx)
        {
            self.pick_work(entry.focus.clone(), window, cx)
        }
    }

    /// 真实重扫与需求级策略预览。自动读取最新目录，无关工作区变化不误阻断当前需求立项。
    fn review_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(b) = &self.board else { return };
        let vault = b.data.vault.clone();
        let page = b.page().cloned();
        let draft = b.form.as_ref().map(|f| f.capture(cx));
        let expected_catalog = self.session.catalog.clone();
        let Some(ws_key) = self.workspace_key() else {
            return;
        };
        self.run("核对需求和仓库", None, window, cx, move |db| {
            let live_catalog = db.load()?;
            if !live_catalog.same_workspace_entry(&expected_catalog, ws_key) {
                return Err(io::Error::other(
                    "当前工作区登记或仓库列表已变化，请先重新核对登记（已保留当前草稿）",
                ));
            }
            let reader = LocalWorkspace::new(db.clone(), live_catalog.clone());
            let shelf = vault.refresh(None, false)?;
            let review = if let Some(draft) = draft {
                Review::Decide(Box::new(prepare_work(
                    &db,
                    &reader,
                    &vault,
                    &live_catalog,
                    &shelf.library,
                    draft,
                )?))
            } else {
                let page = page.ok_or_else(|| io::Error::other("请选择需求"))?;
                if !shelf
                    .library
                    .find(&page.document.key)
                    .is_some_and(|p| p.version == page.version)
                    || !vault.approved(&page)?
                {
                    return Err(io::Error::other("需求原文已变化或无确认记录，请重新核对"));
                }
                let work = page
                    .document
                    .project
                    .as_ref()
                    .ok_or_else(|| io::Error::other("请先立项"))?;
                Review::Inspect(Box::new(project_policy(&db, &reader, &live_catalog, work)?))
            };
            Ok(Response::Review(review).outcome())
        });
    }

    /// 只有确认按钮可以消费预览。主记录已写入后重新读取最新草稿本再移除已消费令牌，防止覆盖并发草案。
    fn publish_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let Some(b) = &mut self.board else { return };
        let Some(Review::Decide(plan)) = b.review.take() else {
            return;
        };
        let vault = b.data.vault.clone();
        let expected_catalog = self.session.catalog.clone();
        let Some(ws_key) = self.workspace_key() else {
            return;
        };
        self.run("复核并保存需求", None, window, cx, move |db| {
            let live_catalog = db.load()?;
            if !live_catalog.same_workspace_entry(&expected_catalog, ws_key) {
                return Err(io::Error::other(
                    "当前工作区登记或仓库列表已变化，请先重新核对登记（已保留当前草稿）",
                ));
            }
            let reader = LocalWorkspace::new(db.clone(), live_catalog.clone());
            let shelf = vault.refresh(None, false)?;
            let token = plan.draft().token;
            let page = confirm_work(&db, &reader, &vault, &live_catalog, &shelf.library, *plan)
                .map_err(|e| match e {
                    SaveError::Refused(e) => e,
                    SaveError::Conflict(_) => {
                        io::Error::other("磁盘原文已变化，保留草稿，请核对后重新预览")
                    }
                })?;
            let id = page.document.key.id.clone();
            let warning = vault
                .notebook()
                .and_then(|mut fresh_book| {
                    fresh_book.drafts.remove(&token);
                    fresh_book.selected = Some(Focus::Page(
                        id.clone(),
                        page.document.round.unwrap_or_default(),
                    ));
                    vault.save_notebook(fresh_book)
                })
                .err()
                .map(|e| e.to_string());
            let sig = db.emit_refresh_signal_with_paths(
                ws_key,
                &["work", "documents"],
                None,
                Some("confirm_work"),
                &[],
            );
            Ok(Response::Published(id, warning)
                .outcome()
                .with_signal(sig, &["work", "documents"]))
        });
    }

    /// 在生效策略已关闭强制人工审核时，显式按当前策略对历史待审草案执行受管自动立项。
    pub(super) fn auto_approve_pending_draft(
        &mut self,
        req_id: String,
        token: gitspace_application::review::Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        let Some(b) = &self.board else { return };
        let vault = b.data.vault.clone();
        let expected_catalog = self.session.catalog.clone();
        let Some(ws_key) = self.workspace_key() else {
            return;
        };
        self.run("按当前策略自动立项", None, window, cx, move |db| {
            let (require_manual, source) = db.effective_manual_project_approval(ws_key)?;
            if require_manual {
                return Err(io::Error::other(format!(
                    "当前生效策略（来源：{source}）已启用强制人工审核，请点击「审核立项草案」人工确认"
                )));
            }
            let live_catalog = db.load()?;
            if !live_catalog.same_workspace_entry(&expected_catalog, ws_key) {
                return Err(io::Error::other(
                    "当前工作区登记或仓库列表已变化，请先重新核对登记（已保留草案）",
                ));
            }
            let reader = LocalWorkspace::new(db.clone(), live_catalog.clone());
            let shelf = vault.refresh(None, false)?;
            let page = shelf
                .library
                .pages
                .get(&req_id)
                .ok_or_else(|| io::Error::other(format!("未找到需求 {req_id}")))?
                .clone();
            let draft = vault
                .notebook()?
                .drafts
                .get(&token)
                .cloned()
                .ok_or_else(|| io::Error::other("待审草案已不存在，请刷新列表"))?;
            if draft.id != req_id || draft.action != Action::Adopt {
                return Err(io::Error::other("待审草案与目标需求不匹配，已拒绝自动立项"));
            }
            if draft.workflow == Workflow::Development && draft.tasks.is_empty() {
                return Err(io::Error::other("研发草案缺少仓库分工，请先补充分工"));
            }
            if draft.base.as_ref().is_some_and(|b| b != &page.version) {
                return Err(io::Error::other(
                    "需求原文自草案生成后已发生变化，请点击「审核立项草案」人工复核",
                ));
            }
            let plan = prepare_work_with_approval(
                &db,
                &reader,
                &vault,
                &live_catalog,
                &shelf.library,
                draft,
                ProjectApproval::AutoPolicy,
            )?;
            let saved = confirm_work_with_approval(
                &db,
                &reader,
                &vault,
                &live_catalog,
                &shelf.library,
                plan,
                ProjectApproval::AutoPolicy,
            )
            .map_err(|e| match e {
                SaveError::Refused(e) => e,
                SaveError::Conflict(_) => {
                    io::Error::other("磁盘原文已变化，已保留草案，请刷新后重试")
                }
            })?;
            let id = saved.document.key.id.clone();
            let warning = vault
                .notebook()
                .and_then(|mut fresh_book| {
                    fresh_book
                        .drafts
                        .retain(|_, d| !(d.action == Action::Adopt && d.id == id));
                    fresh_book.selected = Some(Focus::Page(
                        id.clone(),
                        saved.document.round.unwrap_or_default(),
                    ));
                    vault.save_notebook(fresh_book)
                })
                .err()
                .map(|e| e.to_string());
            let sig = db.emit_refresh_signal_with_paths(
                ws_key,
                &["work", "documents"],
                None,
                Some("auto_approve_draft"),
                &[],
            );
            Ok(Response::Published(id, warning)
                .outcome()
                .with_signal(sig, &["work", "documents"]))
        });
    }

    /// 预览并显式确认将历史 `new + managed + 就绪工作树` 异常需求推进至「进行中」（复用 `Event::Start`）。
    pub(super) fn preview_and_start_managed_req(
        &mut self,
        req_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return;
        }
        let Some(page) = self
            .board
            .as_ref()
            .and_then(|b| b.data.shelf.library.pages.get(&req_id).cloned())
        else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        let expected_catalog = self.session.catalog.clone();
        let owner = cx.weak_entity();
        let doc_key = page.document.key.clone();
        let expected_ws = doc_key.workspace;
        let expected_ver = page.version.clone();
        let ticket = self.ticket;
        let title = page.document.title.clone();
        let catalog_for_bg = expected_catalog.clone();
        let task = cx.background_spawn(async move {
            let live_catalog = db.load()?;
            if !live_catalog.same_workspace_entry(&catalog_for_bg, expected_ws) {
                return Err(io::Error::other("工作区登记已变化，请刷新后重试"));
            }
            let port = LocalWorkspace::new(db, live_catalog);
            port.preview_managed_start(&page)
        });
        cx.spawn_in(window, async move |_, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(expected_ws) || v.ticket != ticket {
                        return;
                    }
                    match res {
                        Ok(preview) if preview.already_active => {
                            v.receipt = Some(format!("需求 {req_id} 已处于进行中，无需重复操作"));
                            v.read_work(false, w, cx);
                        }
                        Ok(preview) if !preview.can_start => {
                            v.error = Some(format!(
                                "暂不满足进入进行中条件 · {}",
                                preview
                                    .reason
                                    .unwrap_or_else(|| "请先创建并绑定受管工作树".into())
                            ));
                            cx.notify();
                        }
                        Ok(preview) => {
                            let ready_list = preview.managed_ready_repos.join("、");
                            let view = cx.weak_entity();
                            let key_run = doc_key.clone();
                            let req_id_dlg = req_id.clone();
                            let title_dlg = title.clone();
                            let exp_ver_dlg = expected_ver.clone();
                            let exp_cat_dlg = expected_catalog.clone();
                            w.open_alert_dialog(cx, move |dialog, _, cx| {
                                let view_ok = view.clone();
                                let key_ok = key_run.clone();
                                let id_ok = req_id_dlg.clone();
                                let exp_ver_ok = exp_ver_dlg.clone();
                                let exp_cat_ok = exp_cat_dlg.clone();
                                let content = v_flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(format!("{req_id_dlg} · {title_dlg}")),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().foreground)
                                            .child("状态变更：新建（new）→ 进行中（active）"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(format!("已核验就绪的受管工作树：{ready_list}")),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child("复用正式交付事件 Event::Start 写入受管审定记录，不修改代码、不创建额外工作树。"),
                                    );
                                dialog
                                    .width(px(460.))
                                    .title("确认同步进入进行中")
                                    .child(content)
                                    .footer(
                                        DialogFooter::new()
                                            .child(
                                                Button::new("cancel-start-managed")
                                                    .small()
                                                    .label("取消")
                                                    .on_click(|_, w, cx| w.close_dialog(cx)),
                                            )
                                            .child(
                                                Button::new("confirm-start-managed")
                                                    .small()
                                                    .primary()
                                                    .label("确认进入进行中")
                                                    .on_click(move |_, w, cx| {
                                                        w.close_dialog(cx);
                                                        let _ = view_ok.update(cx, |this, cx| {
                                                            if this.workspace_key() != Some(expected_ws)
                                                                || this.ticket != ticket
                                                            {
                                                                return;
                                                            }
                                                            let k = key_ok.clone();
                                                            let rid = id_ok.clone();
                                                            let ver = exp_ver_ok.clone();
                                                            let cat = exp_cat_ok.clone();
                                                            this.run(
                                                                "同步进入进行中",
                                                                None,
                                                                w,
                                                                cx,
                                                                move |db| {
                                                                    let live = db.load()?;
                                                                    if !live.same_workspace_entry(
                                                                        &cat,
                                                                        k.workspace,
                                                                    ) {
                                                                        return Err(io::Error::other(
                                                                            "工作区登记已变化，请刷新后重新预览",
                                                                        ));
                                                                    }
                                                                    let entry = live.find(k.workspace)?;
                                                                    if let Ok(VaultStatus::Ready(v)) =
                                                                        db.inspect_vault(entry)
                                                                        && let Ok(shelf) =
                                                                            v.refresh(None, false)
                                                                        && shelf
                                                                            .library
                                                                            .find(&k)
                                                                            .is_none_or(|p| {
                                                                                p.version != ver
                                                                            })
                                                                    {
                                                                        return Err(io::Error::other(
                                                                            "需求原文在预览后已变化，请刷新后重新确认",
                                                                        ));
                                                                    }
                                                                    let port = LocalWorkspace::new(
                                                                        db.clone(),
                                                                        live,
                                                                    );
                                                                    let (_, _) = port
                                                                        .start_managed_implementation(
                                                                            k.clone(),
                                                                        )?;
                                                                    let sig = db
                                                                        .emit_refresh_signal_with_paths(
                                                                            k.workspace,
                                                                            &["work", "documents"],
                                                                            None,
                                                                            Some("requirement_start"),
                                                                            &[],
                                                                        );
                                                                    Ok(Response::Published(rid, None)
                                                                        .outcome()
                                                                        .with_signal(
                                                                            sig,
                                                                            &["work", "documents"],
                                                                        ))
                                                                },
                                                            );
                                                        });
                                                    }),
                                            ),
                                    )
                            });
                        }
                        Err(e) => {
                            v.error = Some(format!("预览进入进行中失败 · {e}"));
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    /// 确认更新轻量需求状态（受管项目需求直接跳往「交付与清理」流程；标为 `done` 时带工作树安全软护栏）。
    pub(super) fn confirm_change_req_state(
        &mut self,
        req_id: String,
        next_state: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(b) = &self.board else {
            self.receipt = Some("本区尚未加载需求文档库，请先刷新需求".into());
            cx.notify();
            return;
        };
        let Some(page) = b.pages().find(|p| p.document.key.id == req_id).cloned() else {
            self.receipt = Some(format!("未在文档库中找到需求 {req_id}"));
            cx.notify();
            return;
        };
        if page.document.project.is_some() {
            self.jump_to_work(
                WorkJump {
                    req_id: Some(req_id),
                    repo: None,
                    kind: WorkJumpKind::Delivery,
                },
                w,
                cx,
            );
            return;
        }
        let vault = b.vault().clone();
        let title = page.document.title.clone();
        let prev_state = page.document.state.clone().unwrap_or_else(|| "new".into());
        let prev_label = requirement_state_label(&prev_state).to_owned();
        let state_label = requirement_state_label(next_state).to_owned();
        let live_wts: Vec<(String, String, Option<String>)> = b
            .summary(&req_id)
            .map(|s| {
                s.worktrees
                    .iter()
                    .map(|wt| {
                        let flag = if wt.is_idle_zero_diff {
                            Some("零改动闲置".to_owned())
                        } else if wt.dirty_count > 0 || wt.untracked_count > 0 {
                            Some(format!(
                                "脏 {} · 未跟踪 {}",
                                wt.dirty_count, wt.untracked_count
                            ))
                        } else if wt.ahead > 0 {
                            Some(format!("领先 {} 提交", wt.ahead))
                        } else {
                            None
                        };
                        (wt.repo.clone(), wt.branch.clone(), flag)
                    })
                    .collect()
            })
            .filter(|v: &Vec<_>| !v.is_empty())
            .unwrap_or_else(|| {
                b.data
                    .worktree_reqs
                    .get(&req_id)
                    .map(|r| {
                        r.worktrees
                            .iter()
                            .map(|wt| (wt.repo.clone(), wt.branch.clone(), None))
                            .collect()
                    })
                    .unwrap_or_default()
            });
        let warn_done = next_state == "done" && !live_wts.is_empty();
        let ticket = self.ticket;
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let o_go = owner.clone();
            let o_clean = owner.clone();
            let o_adopt = owner.clone();
            let v_copy = vault.clone();
            let p_copy = page.clone();
            let id_copy = req_id.clone();
            let id_clean = req_id.clone();
            let id_adopt = req_id.clone();
            let mut body = v_flex().w_full().gap_2p5().child(shell::dialog_kv_card(
                &[
                    ("需求编号", req_id.clone()),
                    ("需求标题", title.clone()),
                    ("状态变更", format!("{prev_label}  →  {state_label}")),
                ],
                false,
                cx,
            ));
            if warn_done {
                let mut wt_list = v_flex().w_full().gap_1();
                for (wi, (repo, branch, flag)) in live_wts.iter().enumerate() {
                    wt_list = wt_list.child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .when(wi > 0, |r| {
                                r.pt_1()
                                    .border_t_1()
                                    .border_color(cx.theme().border.opacity(0.4))
                            })
                            .child(shell::badge(repo.clone(), shell::Tone::Warning, cx))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(branch.clone()),
                            )
                            .when_some(flag.as_ref(), |r, lbl| {
                                r.child(shell::badge(
                                    lbl.clone(),
                                    if lbl.starts_with("脏") {
                                        shell::Tone::Danger
                                    } else {
                                        shell::Tone::Neutral
                                    },
                                    cx,
                                ))
                            }),
                    );
                }
                body = body
                    .child(shell::dialog_notice(
                        "triangle-alert",
                        format!(
                            "检测到该需求仍挂载 {} 棵活跃工作树。轻量标记已完成不会自动删除工作树或检查未提交改动/未合入提交，请先核实清理或升级为受管交付。",
                            live_wts.len()
                        ),
                        shell::Tone::Warning,
                        cx,
                    ))
                    .child(shell::dialog_scroll_card(
                        "chg-req-wts",
                        px(140.),
                        wt_list,
                        cx,
                    ));
            }
            let mut footer = DialogFooter::new().child(
                Button::new("chg-req-cancel")
                    .small()
                    .label("取消")
                    .on_click(|_, w, cx| w.close_dialog(cx)),
            );
            if warn_done {
                footer = footer
                    .child(
                        Button::new("chg-req-clean")
                            .small()
                            .outline()
                            .label("先去查看工作树")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                let _ = o_clean.update(cx, |v, cx| {
                                    if v.ticket != ticket {
                                        return;
                                    }
                                    v.jump_to_work(
                                        WorkJump {
                                            req_id: Some(id_clean.clone()),
                                            repo: None,
                                            kind: WorkJumpKind::View,
                                        },
                                        w,
                                        cx,
                                    );
                                });
                            }),
                    )
                    .child(
                        Button::new("chg-req-adopt")
                            .small()
                            .outline()
                            .label("升级受管交付")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                let _ = o_adopt.update(cx, |v, cx| {
                                    if v.ticket != ticket {
                                        return;
                                    }
                                    v.jump_to_work(
                                        WorkJump {
                                            req_id: Some(id_adopt.clone()),
                                            repo: None,
                                            kind: WorkJumpKind::View,
                                        },
                                        w,
                                        cx,
                                    );
                                    v.edit_current(w, cx);
                                });
                            }),
                    );
            }
            footer = footer.child(
                Button::new("chg-req-confirm")
                    .small()
                    .primary()
                    .label(if warn_done {
                        "已知晓，仅更新轻量状态"
                    } else {
                        "确认标记"
                    })
                    .on_click(move |_, w, cx| {
                        w.close_dialog(cx);
                        let vault = v_copy.clone();
                        let page = p_copy.clone();
                        let id_done = id_copy.clone();
                        let _ = o_go.update(cx, |v, cx| {
                            if v.ticket == ticket {
                                v.apply_req_state_update(
                                    vault, page, id_done, next_state, ticket, w, cx,
                                );
                            }
                        });
                    }),
            );
            dialog
                .width(px(if warn_done { 620. } else { 520. }))
                .title(if warn_done {
                    "风险确认：仍有关联活跃工作树"
                } else {
                    "确认更新需求状态"
                })
                .description("将通过受控文档写入协议仅更新 frontmatter 中的 state 字段。")
                .child(body)
                .footer(footer)
        });
    }

    /// 在后台线程执行轻量需求状态更新并在原会话上下文内回写提示。
    #[allow(clippy::too_many_arguments)]
    fn apply_req_state_update(
        &mut self,
        vault: LocalVault,
        page: Arc<Page>,
        id_done: String,
        next_state: &'static str,
        ticket: u64,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = cx.background_spawn(async move {
            gitspace_application::documents::set_requirement_state(&vault, page, next_state)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.ticket != ticket {
                        return;
                    }
                    match res {
                        Ok(_) => {
                            let label = requirement_state_label(next_state);
                            v.error = None;
                            v.receipt = Some(format!("已将需求 {id_done} 状态更新为 {label}"));
                            v.desk = None;
                            v.read_work(false, w, cx);
                        }
                        Err(SaveError::Conflict(_)) => {
                            v.error = Some(format!("需求 {id_done} 在外部已变更，请刷新后重试"));
                        }
                        Err(SaveError::Refused(e)) => {
                            v.error = Some(format!("更新需求状态失败 · {e}"));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }
}

/// 委派应用层 `count_requirements`，保证桌面端、概览、底栏与 MCP 统计口径完全唯一。
pub(super) fn compute_requirement_counts(
    pages: &BTreeMap<String, Arc<Page>>,
    drafts: &BTreeMap<gitspace_application::review::Uuid, Proposal>,
    summaries: &BTreeMap<String, RequirementSummary>,
    worktree_reqs: &BTreeMap<String, DiscoveredReq>,
) -> RequirementCounts {
    let wt_counts: BTreeMap<String, usize> = summaries
        .iter()
        .filter(|(_, s)| !s.worktrees.is_empty())
        .map(|(id, s)| (id.clone(), s.worktrees.len()))
        .collect();
    let wt_only_ids: BTreeSet<String> = worktree_reqs.keys().cloned().collect();
    gitspace_application::work::count_requirements(pages, drafts, &wt_counts, &wt_only_ids)
}

#[cfg(test)]
mod tests {
    use super::{compute_requirement_counts, parse_handoff_section};
    use gitspace_application::review::Uuid;
    use gitspace_application::work::{Action, Proposal};
    use gitspace_domain::{WorkspaceKey, documents::Layout};
    use std::{collections::BTreeMap, sync::Arc};

    fn make_req_page(
        ws: WorkspaceKey,
        id: &str,
        state: &str,
        managed: bool,
    ) -> Result<Arc<gitspace_application::documents::Page>, String> {
        let layout = Layout::default();
        let (path, base_raw) = gitspace_domain::documents::Draft {
            id: id.to_owned(),
            kind: gitspace_domain::documents::Kind::Requirement,
            title: id.to_owned(),
            slug: None,
            tags: Vec::new(),
            body: format!("# {id}\n"),
        }
        .render(ws, &layout, 2026)?;
        let with_state = gitspace_domain::documents::Document::replace_property(
            &base_raw,
            &layout,
            gitspace_domain::documents::Property::State,
            state,
        )?;
        let raw: Arc<str> = if managed {
            gitspace_domain::documents::Project {
                opened_by: Uuid::new_v4(),
                workflow: gitspace_domain::documents::Workflow::Investigation,
                repositories: vec![],
                closure: None,
                approval: Some(gitspace_domain::documents::ProjectApproval::AutoPolicy),
                delivery: None,
                history: vec![],
            }
            .initiate(&with_state, &layout)?
            .into()
        } else {
            with_state.into()
        };
        let page = gitspace_application::documents::Page::parse(ws, &layout, path, raw)?;
        assert_eq!(page.document.project.is_some(), managed);
        Ok(Arc::new(page))
    }

    #[test]
    fn requirement_counts_dedup_attached_adopt_and_conclude_drafts() -> Result<(), String> {
        let ws = WorkspaceKey(Uuid::new_v4());
        let mut pages = BTreeMap::new();
        for i in 1..=54 {
            let id = format!("REQ-20261201-{i:03}");
            pages.insert(id.clone(), make_req_page(ws, &id, "done", true)?);
        }
        let new_id = "REQ-20261225-001".to_owned();
        pages.insert(new_id.clone(), make_req_page(ws, &new_id, "new", false)?);

        let mut drafts = BTreeMap::new();
        let mut adopt = Proposal::new(ws);
        adopt.action = Action::Adopt;
        adopt.id = new_id.clone();
        drafts.insert(adopt.token, adopt.clone());

        let mut conclude = Proposal::new(ws);
        conclude.action = Action::Conclude;
        conclude.id = "REQ-20261201-001".into();
        drafts.insert(conclude.token, conclude);

        // 54 已完成 + 1 新建（附着 1 份 Adopt + 1 份 Conclude）：需求总数必须为 55，绝不出现 56/57。
        let before =
            compute_requirement_counts(&pages, &drafts, &BTreeMap::new(), &BTreeMap::new());
        assert_eq!(before.total_requirements, 55);
        assert_eq!(before.triage, 1);
        assert_eq!(before.attached_plan_drafts, 2);
        assert_eq!(before.standalone_drafts, 0);

        // 立项完成后需求总数仍为 55，状态进入 Ready（已立项）。
        pages.insert(new_id.clone(), make_req_page(ws, &new_id, "new", true)?);
        drafts.remove(&adopt.token);
        let after = compute_requirement_counts(&pages, &drafts, &BTreeMap::new(), &BTreeMap::new());
        assert_eq!(after.total_requirements, 55);
        assert_eq!(after.triage, 0);
        assert_eq!(after.ready, 1);
        assert_eq!(after.attached_plan_drafts, 1);
        Ok(())
    }

    #[test]
    fn parse_handoff_section_supports_numbered_and_unnumbered_headings() {
        let doc = "\
# Handoff — REQ-20261222-011

> 更新时间：2026-12-22

## 1. 目标
修复需求工作台全部复核问题

## 2. 已完成
- 完成 P0 止血
- 完成 P1 门禁

## 3. 关键决策
- （暂无）

## 4. 阻塞与风险
- （待补充）

## 5. 下一步
- 执行全仓验证

## 证据引用
- cargo test-core
";
        assert_eq!(
            parse_handoff_section(doc, "目标"),
            "修复需求工作台全部复核问题"
        );
        assert_eq!(
            parse_handoff_section(doc, "已完成"),
            "完成 P0 止血\n完成 P1 门禁"
        );
        assert_eq!(parse_handoff_section(doc, "关键决策"), "");
        assert_eq!(parse_handoff_section(doc, "阻塞与风险"), "");
        assert_eq!(parse_handoff_section(doc, "下一步"), "执行全仓验证");
        assert_eq!(parse_handoff_section(doc, "证据引用"), "cargo test-core");
        assert_eq!(
            parse_handoff_section("## 目标\n旧格式内容\n## 下一步\n- 继续", "目标"),
            "旧格式内容"
        );
    }
}
