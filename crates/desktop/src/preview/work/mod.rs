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
        confirm_append_repositories, confirm_work, confirm_work_with_approval,
        overview::{
            ArtifactsSummary, CicdLinkSummary, PlanDraftSummary, RequirementSummary, SummaryInput,
            WorktreeLiveStatus, build_requirement_summary, derive_delivery_signals,
        },
        prepare_append_repositories, prepare_work, prepare_work_with_approval, project_policy,
    },
};
use gitspace_domain::{
    CheckoutIdentity,
    delivery::SuggestedAction,
    documents::{
        Assignment, Changes as DocChanges, GovernanceMode, Kind, ProjectApproval,
        RequirementCounts, StageKind, WorkBucket, WorkGroupBy, WorkItemMeta, WorkQuery,
        WorkQueueFilter, WorkViewMode, Workflow, WorktreeActivityFilter, classify_work_item,
        extract_requirement_from_worktree, matches_query, matches_requirement_id,
        requirement_state_label,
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

/// 解析 `handoff.md` 中指定段落的内容（委托应用层纯解析器）。
pub(super) fn parse_handoff_section(content: &str, title: &str) -> String {
    gitspace_application::handoff::parse_handoff_section(content, title)
}

/// 复用一阶段已采集的检出选项，零 `git status` 轻量聚合各仓活跃需求工作树（支持协作取消）。
pub(super) fn scan_worktree_reqs_from_options(
    db: &LocalRegistry,
    catalog: &gitspace_application::Catalog,
    ws_root: &Path,
    repo_checkouts: &[(CheckoutIdentity, Vec<gitspace_workspace::CheckoutOption>)],
    cancel: &gitspace_workspace::CancelToken,
) -> io::Result<BTreeMap<String, DiscoveredReq>> {
    cancel.check()?;
    let port = LocalWorkspace::with_cancel(db.clone(), catalog.clone(), cancel.clone());
    let ws_canon = ws_root.canonicalize().ok();
    let mut map: BTreeMap<String, DiscoveredReq> = BTreeMap::new();
    for (primary, options) in repo_checkouts {
        cancel.check()?;
        let repo_rel = primary.relative_path.display().to_string();
        let journal = port.journal(primary).unwrap_or_default();
        for opt in options {
            cancel.check()?;
            if opt.is_primary
                || opt.is_template
                || crate::preview::git::commands::is_template_worktree_path(&opt.path)
            {
                continue;
            }
            let opt_canon = opt.path.canonicalize().ok();
            let matched = journal.bindings.iter().find(|b| {
                ws_canon.as_ref().is_some_and(|wr| {
                    let bp = wr.join(&b.checkout.relative_path);
                    bp == opt.path
                        || opt_canon
                            .as_ref()
                            .is_some_and(|c| bp.canonicalize().ok().as_ref() == Some(c))
                }) || b.location.path == opt.path
            });
            let owner_id = matched.and_then(|b| b.owner.as_ref().map(|t| t.key.id.clone()));
            let Some((id, title)) = owner_id
                .map(|oid| (oid.clone(), oid))
                .or_else(|| extract_req_from_worktree(&opt.branch, &opt.path))
            else {
                continue;
            };
            let checkout = match matched {
                Some(b) if opt_canon.is_some() => b.checkout.clone(),
                _ => match port.resolve_worktree(primary, &opt.path) {
                    Ok(co) => co,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                    Err(_) => continue,
                },
            };
            let link = WorktreeLink {
                repo: repo_rel.clone(),
                branch: opt.branch.clone(),
                path: opt.path.clone(),
                checkout,
            };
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
    Ok(map)
}

/// 只读工作树扫描结果：需求聚合映射、模板工作树与全量实况状态。
pub(super) type WorktreeScanResult = (
    (BTreeMap<String, DiscoveredReq>, Vec<WorktreeLink>),
    Vec<WorktreeLiveStatus>,
);

/// 完整只读扫描：按仓库有界并行（≤3 线程，匹配 16GB 预算），同时返回聚合需求工作树、模板工作树与全量实况状态列表。
pub(super) fn scan_worktrees_full(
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
    workflow_mode: gitspace_domain::policy::WorkflowMode,
    workflow_mode_source: String,
}

/// 首页只读取已绑定的主记录。通过独立凭据核实已声明状态，无需访问 Git。
pub(super) fn load(vault: LocalVault, new: bool) -> io::Result<Outcome> {
    let mut data = snapshot_cancellable(vault, None, &gitspace_workspace::CancelToken::new())?;
    populate_summaries_and_caches(&mut data, None);
    Ok(Response::Loaded(data, new).outcome())
}

/// 读取需求主记录并同步聚合各仓库活跃关联工作树、实况状态、CI/CD 关联与三层产物缓存。
pub(super) fn load_with_worktrees(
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
    let (wf_mode, wf_src) = match db.effective_workflow_mode(profile.workspace.key) {
        Ok(pair) => pair,
        Err(e) => (
            gitspace_domain::policy::WorkflowMode::Lite,
            format!("策略异常：{e}"),
        ),
    };
    data.workflow_mode = wf_mode;
    data.workflow_mode_source = wf_src;
    let ((reqs, templates), live_all) = scan_worktrees_full(db, catalog, profile);
    data.worktree_reqs = reqs;
    data.template_worktrees = templates;
    data.live_worktrees = live_all;
    data.worktrees_scanned = true;
    populate_summaries_and_caches(&mut data, Some(db));
    Ok(Response::Loaded(data, new).outcome())
}

/// 流转后同一窗口重新核准主记录与立项凭据，再恢复需求选择。
pub(super) fn snapshot(vault: LocalVault) -> io::Result<Snapshot> {
    snapshot_cancellable(vault, None, &gitspace_workspace::CancelToken::new())
}

/// 可取消且可复用已有 `Shelf` 的需求快照构建。
pub(super) fn snapshot_cancellable(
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
        workflow_mode: gitspace_domain::policy::WorkflowMode::Lite,
        workflow_mode_source: "默认".into(),
    })
}

/// 读取 `原始需求.md` 的有界预览（最多 64 KiB）与完整文件（上限 4 MiB）摘要；拒绝符号链接与非普通文件。
pub(super) fn read_original_capped_with_digest(req_dir: &Path) -> Option<(Option<String>, String)> {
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
pub(super) struct PopulatedCaches {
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
pub(super) fn populate_summaries_and_caches(data: &mut Snapshot, db: Option<&LocalRegistry>) {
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
    pub(super) fn outcome(self) -> Outcome {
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
pub(super) struct Row {
    name: String,
    checked: bool,
    chosen: TaskInput,
    current: Option<TaskInput>,
    item: Entity<InputState>,
    overrides: Entity<InputState>,
}

/// 只承载可编辑内容。立项不开放工作流状态或手工审批字段。
pub(super) struct Form {
    draft: Proposal,
    pub(super) lightweight: bool,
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
    pub(super) fn new(
        draft: Proposal,
        profile: &gitspace_application::Registration,
        default_lightweight: bool,
        window: &mut Window,
        cx: &mut Context<WorkspacePreview>,
    ) -> io::Result<Self> {
        let lightweight =
            draft.action == Action::Create && draft.tasks.is_empty() && default_lightweight;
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
            lightweight,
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
    pub(super) fn capture(&self, cx: &App) -> Proposal {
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
pub(super) struct WorkNode {
    dirs: BTreeMap<String, WorkNode>,
    items: Vec<usize>,
}

impl WorkNode {
    pub(super) fn count(&self) -> usize {
        self.items.len() + self.dirs.values().map(WorkNode::count).sum::<usize>()
    }

    pub(super) fn is_hoistable_req(&self, name: &str) -> bool {
        self.dirs.is_empty() && self.items.len() == 1 && name.contains("__")
    }

    pub(super) fn flatten(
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
pub(super) fn build_work_rows(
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

pub(super) type ActiveMdCache = std::cell::RefCell<
    Option<(
        (String, String, bool),
        Arc<super::documents::CompiledMarkdown>,
    )>,
>;

mod board;
mod handlers;
#[cfg(test)]
mod tests;
pub(in crate::preview) use board::Board;
use handlers::compute_requirement_counts;
