//! 本地 CI/CD 日志落盘、分目标构建日志、历史轮转清理及从运行日志反推线上部署版本。

use super::{CicdRunMode, CicdRunRecord, TargetStage};
use gitspace_git::cicd::{BranchCompareReport, compare_branch_with_deployed, is_valid_oid};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::UNIX_EPOCH,
};

/// 机器可解析的单目标部署元数据行前缀，便于后续直接从日志文本反推线上运行版本。
pub const DEPLOY_META_PREFIX: &str = "[GITSPACE_DEPLOY_META] ";

/// 从运行记录或日志中识别出的服务器当前部署版本信息。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployedVersionInfo {
    /// 部署环境标识。
    pub env_id: String,
    /// 目标标识。
    pub target_id: String,
    /// 仓库相对路径。
    pub repo_rel: String,
    /// 识别出的完整提交 OID。
    pub commit_oid: String,
    /// 部署使用的分支名。
    pub branch: String,
    /// 对应的运行 ID（或日志文件名）。
    pub run_id: String,
    /// 运行开始时间文本。
    pub started_at: String,
    /// 该次部署明确剔除的提交 OID 列表。
    #[serde(default)]
    pub dropped_commits: Vec<String>,
    /// 证据来源：`run_record` / `log_meta` / `external_log`。
    pub source: String,
}

/// 写入单行 `[GITSPACE_DEPLOY_META] {...}` 的载荷结构。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct DeployMetaLine {
    pub env: String,
    pub mode: String,
    pub target: String,
    pub repo: String,
    pub branch: String,
    pub commit: String,
    #[serde(default)]
    pub base_oid: Option<String>,
    #[serde(default)]
    pub release_branch: Option<String>,
    #[serde(default)]
    pub included: Vec<String>,
    #[serde(default)]
    pub dropped: Vec<String>,
    pub passed: bool,
}

/// 线程安全的运行总日志与分目标日志写入器。
pub(super) struct RunLogWriter {
    pub run_dir: PathBuf,
    pub run_log_path: PathBuf,
    pub build_logs_dir: PathBuf,
    pub upload_logs_dir: PathBuf,
    pub cd_logs_dir: PathBuf,
    run_file: Mutex<File>,
}

/// 将目标 ID 清洗为安全的文件名片段。
fn safe_target_name(target_id: &str) -> String {
    let safe: String = target_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if safe.is_empty() {
        "target".into()
    } else {
        safe
    }
}

impl RunLogWriter {
    /// 创建 `<log_root>/<run_id>/run.log` 与 `build-logs/`、`upload-logs/`、`cd-logs/` 目录。
    pub fn create(log_root: &Path, run_id: &str) -> io::Result<Self> {
        let run_dir = log_root.join(run_id);
        let build_logs_dir = run_dir.join("build-logs");
        let upload_logs_dir = run_dir.join("upload-logs");
        let cd_logs_dir = run_dir.join("cd-logs");
        fs::create_dir_all(&build_logs_dir)?;
        fs::create_dir_all(&upload_logs_dir)?;
        fs::create_dir_all(&cd_logs_dir)?;
        let run_log_path = run_dir.join("run.log");
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&run_log_path)?;
        Ok(Self {
            run_dir,
            run_log_path,
            build_logs_dir,
            upload_logs_dir,
            cd_logs_dir,
            run_file: Mutex::new(file),
        })
    }

    /// 追加一行到总运行日志。
    pub fn append_run(&self, line: &str) {
        if let Ok(mut f) = self.run_file.lock() {
            let _ = writeln!(f, "{line}");
            let _ = f.flush();
        }
    }

    /// 返回某目标的独立构建日志文件路径。
    pub fn target_log_path(&self, target_id: &str) -> PathBuf {
        self.build_logs_dir
            .join(format!("{}.log", safe_target_name(target_id)))
    }

    /// 返回某目标的独立上传日志文件路径。
    pub fn upload_log_path(&self, target_id: &str) -> PathBuf {
        self.upload_logs_dir
            .join(format!("{}.log", safe_target_name(target_id)))
    }

    /// 返回某目标的独立远端 CD 日志文件路径。
    pub fn cd_log_path(&self, target_id: &str) -> PathBuf {
        self.cd_logs_dir
            .join(format!("{}.log", safe_target_name(target_id)))
    }

    /// 写入一条结构化部署元数据记录。
    pub fn write_meta(&self, meta: &DeployMetaLine) {
        if let Ok(json) = serde_json::to_string(meta) {
            self.append_run(&format!("{DEPLOY_META_PREFIX}{json}"));
        }
    }

    /// 将最终运行记录持久化为 `<run_dir>/manifest.json`。
    pub fn write_manifest(&self, record: &CicdRunRecord) {
        if let Ok(bytes) = serde_json::to_vec_pretty(record) {
            let tmp = self.run_dir.join("manifest.json.tmp");
            let dst = self.run_dir.join("manifest.json");
            if fs::write(&tmp, bytes).is_ok() {
                let _ = fs::rename(&tmp, &dst);
            }
        }
    }
}

/// 按名称与修改时间清理超出 `keep` 份的 `run-*` 日志或制品目录，绝不触碰无关文件。
pub fn prune_old_entries(root: &Path, keep: usize, prefix: &str) -> io::Result<usize> {
    if !root.is_dir() {
        return Ok(0);
    }
    let mut entries = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with(prefix) {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH);
        entries.push((modified, name_str.into_owned(), entry.path()));
    }
    // 先按名称倒序（`run-<unix_ts>` 天然单调），修改时间相同时也能稳定排序。
    entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut removed = 0usize;
    for (_, _, path) in entries.into_iter().skip(keep) {
        let res = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        if res.is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

/// 从单行外部日志文本中提取 40/64 位十六进制提交 OID（兼容 `commit=<oid>` / `HEAD=<oid>`）。
fn extract_oid_from_line(line: &str) -> Option<String> {
    for marker in ["commit=", "COMMIT=", "HEAD=", "head=", "oid=", "OID="] {
        if let Some(pos) = line.find(marker) {
            let rest = &line[pos + marker.len()..];
            let token: String = rest.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
            if is_valid_oid(&token) {
                return Some(token.to_ascii_lowercase());
            }
        }
    }
    None
}

/// 在单份 `run.log` 中倒序扫描匹配环境与目标的最新成功 `[GITSPACE_DEPLOY_META]` 行。
fn scan_run_log_meta(
    path: &Path,
    run_id: &str,
    env_id: &str,
    repo_rel: &str,
    target_id: &str,
) -> Option<DeployedVersionInfo> {
    let text = fs::read_to_string(path).ok()?;
    for line in text.lines().rev() {
        let Some(raw) = line.strip_prefix(DEPLOY_META_PREFIX) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<DeployMetaLine>(raw) else {
            continue;
        };
        if !meta.passed || meta.env != env_id {
            continue;
        }
        if !matches!(meta.mode.as_str(), "build_and_deploy" | "deploy_only") {
            continue;
        }
        if meta.target != target_id && meta.repo != repo_rel {
            continue;
        }
        if !is_valid_oid(&meta.commit) {
            continue;
        }
        return Some(DeployedVersionInfo {
            env_id: meta.env,
            target_id: meta.target,
            repo_rel: meta.repo,
            commit_oid: meta.commit.to_ascii_lowercase(),
            branch: meta.release_branch.unwrap_or(meta.branch),
            run_id: run_id.to_owned(),
            started_at: String::new(),
            dropped_commits: meta.dropped,
            source: "log_meta".into(),
        });
    }
    None
}

/// 在内存运行记录与磁盘日志目录中识别指定环境与目标最新一次成功部署的版本信息。
pub fn infer_latest_deployed_version(
    runs: &[CicdRunRecord],
    log_roots: &[PathBuf],
    env_id: &str,
    repo_rel: &str,
    target_id: &str,
) -> Option<DeployedVersionInfo> {
    // 1. 优先查持久化运行记录（最新在前）
    for run in runs {
        if run.env_id != env_id
            || !matches!(
                run.mode,
                CicdRunMode::BuildAndDeploy | CicdRunMode::DeployOnly
            )
        {
            continue;
        }
        if let Some(t) = run.targets.iter().find(|t| {
            (t.id == target_id || t.repo_rel == repo_rel)
                && t.stage == TargetStage::Passed
                && is_valid_oid(t.commit_oid.trim())
        }) {
            return Some(DeployedVersionInfo {
                env_id: run.env_id.clone(),
                target_id: t.id.clone(),
                repo_rel: t.repo_rel.clone(),
                commit_oid: t.commit_oid.trim().to_ascii_lowercase(),
                branch: t.release_branch.clone().unwrap_or_else(|| t.branch.clone()),
                run_id: run.run_id.clone(),
                started_at: run.started_at.clone(),
                dropped_commits: t.dropped_commits.clone(),
                source: "run_record".into(),
            });
        }
    }

    // 2. 扫描 log_roots 下的 run-* 目录（manifest.json / run.log）
    for root in log_roots {
        if !root.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        let mut run_dirs = Vec::new();
        let mut ext_logs = Vec::new();
        let ext_prefix = format!("deploy-{env_id}-");
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            if path.is_dir() && name.starts_with("run-") {
                run_dirs.push((name, path));
            } else if path.is_file() && name.starts_with(&ext_prefix) && name.ends_with(".log") {
                ext_logs.push((name, path));
            }
        }
        run_dirs.sort_by(|a, b| b.0.cmp(&a.0));
        for (name, dir) in run_dirs {
            let manifest_path = dir.join("manifest.json");
            if let Ok(raw) = fs::read_to_string(&manifest_path)
                && let Ok(run) = serde_json::from_str::<CicdRunRecord>(&raw)
                && run.env_id == env_id
                && matches!(
                    run.mode,
                    CicdRunMode::BuildAndDeploy | CicdRunMode::DeployOnly
                )
                && let Some(t) = run.targets.iter().find(|t| {
                    (t.id == target_id || t.repo_rel == repo_rel)
                        && t.stage == TargetStage::Passed
                        && is_valid_oid(t.commit_oid.trim())
                })
            {
                return Some(DeployedVersionInfo {
                    env_id: run.env_id,
                    target_id: t.id.clone(),
                    repo_rel: t.repo_rel.clone(),
                    commit_oid: t.commit_oid.trim().to_ascii_lowercase(),
                    branch: t.release_branch.clone().unwrap_or_else(|| t.branch.clone()),
                    run_id: run.run_id,
                    started_at: run.started_at,
                    dropped_commits: t.dropped_commits.clone(),
                    source: "log_meta".into(),
                });
            }
            let log_path = dir.join("run.log");
            if let Some(info) = scan_run_log_meta(&log_path, &name, env_id, repo_rel, target_id) {
                return Some(info);
            }
        }

        // 3. 兼容外部部署脚本生成的 deploy-<env>-*.log
        ext_logs.sort_by(|a, b| b.0.cmp(&a.0));
        for (name, path) in ext_logs {
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            for line in text.lines().rev() {
                if !line.contains(target_id) && !line.contains(repo_rel) {
                    continue;
                }
                if let Some(oid) = extract_oid_from_line(line) {
                    return Some(DeployedVersionInfo {
                        env_id: env_id.to_owned(),
                        target_id: target_id.to_owned(),
                        repo_rel: repo_rel.to_owned(),
                        commit_oid: oid,
                        branch: String::new(),
                        run_id: name,
                        started_at: String::new(),
                        dropped_commits: Vec::new(),
                        source: "external_log".into(),
                    });
                }
            }
        }
    }

    None
}

/// 安全读取日志文件末尾最多 `max_lines` 行（使用环形缓冲避免大文件撑爆内存）。
pub fn read_log_tail_lines(path: &Path, max_lines: usize) -> io::Result<Vec<String>> {
    if !path.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("日志文件不存在 · {}", path.display()),
        ));
    }
    let limit = max_lines.max(1);
    let file = File::open(path)?;
    let mut ring: VecDeque<String> = VecDeque::with_capacity(limit.min(1024));
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        if ring.len() >= limit {
            ring.pop_front();
        }
        ring.push_back(line);
    }
    Ok(ring.into_iter().collect())
}

/// 联合识别指定环境的线上最新部署版本，并与目标开发分支进行提交对比。
#[allow(clippy::too_many_arguments)]
pub fn compare_target_with_deployed(
    repo_dir: &Path,
    dev_ref: &str,
    runs: &[CicdRunRecord],
    log_roots: &[PathBuf],
    env_id: &str,
    repo_rel: &str,
    target_id: &str,
    limit: usize,
) -> io::Result<(Option<DeployedVersionInfo>, BranchCompareReport)> {
    let deployed = infer_latest_deployed_version(runs, log_roots, env_id, repo_rel, target_id);
    let dropped = deployed
        .as_ref()
        .map(|d| d.dropped_commits.as_slice())
        .unwrap_or(&[]);
    let report = compare_branch_with_deployed(
        repo_dir,
        dev_ref,
        deployed.as_ref().map(|d| d.commit_oid.as_str()),
        dropped,
        limit,
    )?;
    Ok((deployed, report))
}
