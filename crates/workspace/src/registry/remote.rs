//! 外置 CLI 使用单行 JSON 输入输出，不经 shell 或仓内同名程序。先记请求，超时后只允许对账。
use super::{LocalRegistry, read_json, read_regular, trees::run, write_json};
use crate::LocalWorkspace;
use gitspace_application::{
    documents::Page,
    policy::Fingerprint,
    remote::{self, Plan, Record, Row},
};
use gitspace_domain::remote::{Action, ResultSet};
use std::{
    io::{self, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

/// 可读计划含实际可执行文件摘要，切换程序必须重新确认。
#[derive(Clone, Debug)]
pub struct Invocation {
    plan: Plan,
    program: PathBuf,
    digest: Fingerprint,
}
impl Invocation {
    /// 桌面核对程序路径与请求字段。
    pub fn plan(&self) -> &Plan {
        &self.plan
    }
    /// 核对实际程序，不执行版本命令。
    pub fn program(&self) -> &std::path::Path {
        &self.program
    }
}

/// 只保留符合完整契约的小型响应。不向 UI 传递 stderr 或调试日志。
fn invoke(
    mut cmd: Command,
    record: &Record,
    ops_prefs: &crate::OpsPrefs,
) -> io::Result<(Option<ResultSet>, bool)> {
    let mut request = serde_json::to_vec(&record.input)?;
    request.push(b'\n');
    if request.len() > 4096 {
        return Err(io::Error::other("提供方请求过大"));
    }
    let mut child = cmd
        .arg("--gitspace-json")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let response = child.stdout.take().map(run::drain);
    if !child
        .stdin
        .take()
        .is_some_and(|mut w| w.write_all(&request).is_ok())
    {
        run::terminate(&mut child);
        return Err(io::Error::other("远端适配器未接收请求"));
    }
    let start = Instant::now();
    let ok = loop {
        match child.try_wait() {
            Ok(Some(exit)) => break exit.success(),
            Ok(None)
                if start.elapsed() < Duration::from_secs(30)
                    && run::resources_with_prefs(ops_prefs).is_ok() =>
            {
                std::thread::sleep(Duration::from_millis(220))
            }
            _ => {
                run::terminate(&mut child);
                break false;
            }
        }
    };
    let Some(bytes) = response else {
        return Ok((None, false));
    };
    for _ in 0..20 {
        if Arc::strong_count(&bytes) == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let closed = Arc::strong_count(&bytes) == 1;
    let bytes = bytes
        .lock()
        .map_err(|_| io::Error::other("适配器响应不完整"))?;
    if !closed || bytes.len() > 16384 {
        return Ok((None, false));
    }
    let result = serde_json::from_slice::<ResultSet>(&bytes).ok();
    Ok((result, ok))
}

impl LocalRegistry {
    /// 同一建树收据和规则名各有独立的未结请求，不将配置改变当成解除占用。
    fn pipeline_path(
        &self,
        tree: &gitspace_domain::trees::Binding,
        id: &str,
    ) -> io::Result<PathBuf> {
        let id = Fingerprint::of(&(tree.receipt, id))?;
        Ok(self
            .folder(tree.checkout.repo.workspace)
            .join(format!("pipeline-{}.json", id.0)))
    }
    /// 只读最近一次持久化结果，绝不在打开界面时隐式触发远端 CLI。
    pub fn pipeline_record(&self, row: &Row) -> io::Result<Option<Record>> {
        self.tree_pipeline(&row.tree, &row.adapter.id)
    }
    /// 按原绑定读取，不主动调用 CLI。
    pub(super) fn tree_pipeline(
        &self,
        tree: &gitspace_domain::trees::Binding,
        id: &str,
    ) -> io::Result<Option<Record>> {
        match read_json::<Record>(&self.pipeline_path(tree, id)?) {
            Ok(r)
                if r.tree == tree.receipt
                    && r.result.as_ref().is_none_or(|v| v.matches(&r.input)) =>
            {
                Ok(Some(r))
            }
            Ok(_) => Err(io::Error::other("远端收据与当前任务树不匹配")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl LocalWorkspace {
    /// 当前仓的生效声明与原运行号。本地刷新不请求远端。
    pub fn pipelines(&self, page: Arc<Page>, repo: &str) -> io::Result<Vec<Row>> {
        let mut rows = remote::rows(self, page, repo)?;
        for row in &mut rows {
            row.prior = self.registry.pipeline_record(row)?;
        }
        Ok(rows)
    }
    /// 真正执行前比较原登记版本与最新 CLI 程序摘要。
    fn provider(&self, plan: &Plan) -> io::Result<(Command, PathBuf, Fingerprint)> {
        let row = plan.row();
        let key = row.page.document.key.workspace;
        let workspace = &self.catalog.find(key)?.root.path;
        let rows = self.pipelines(row.page.clone(), &row.repo)?;
        let now = rows
            .iter()
            .find(|r| r.adapter.id == row.adapter.id)
            .ok_or_else(|| io::Error::other("原提供方已停用"))?;
        plan.check(now, self.registry.manual(key)?)?;
        let task = now
            .tree
            .owner
            .as_ref()
            .ok_or_else(|| io::Error::other("原任务树失效"))?;
        if self.bound_root(&task.primary, &now.tree.checkout)? != row.cwd {
            return Err(io::Error::other("工作目录已变化"));
        }
        let ops_prefs = self
            .registry
            .load_app_prefs()
            .map(|p| p.ops)
            .unwrap_or_default();
        let cmd = run::command_with_prefs(
            &row.cwd,
            workspace,
            std::slice::from_ref(&row.adapter.program),
            &ops_prefs,
        )?;
        let path = PathBuf::from(cmd.get_program()).canonicalize()?;
        let digest = Fingerprint::bytes(&read_regular(&path, 128 * 1024 * 1024)?);
        Ok((cmd, path, digest))
    }
    /// 连只读请求也先显示将运行的外部适配器，未配置时直接报告原因。
    pub fn prepare_pipeline(&self, row: &Row, action: Action) -> io::Result<Invocation> {
        let plan = row.plan(
            action,
            self.registry.manual(row.page.document.key.workspace)?,
        )?;
        let (_, program, digest) = self.provider(&plan)?;
        Ok(Invocation {
            plan,
            program,
            digest,
        })
    }
    /// 触发超时仍保留原请求号。CLI 启动或通信失败不能作为未触发的证明。
    pub fn execute_pipeline(&self, call: &Invocation) -> io::Result<()> {
        let row = call.plan.row();
        let _guard = self
            .registry
            .lock_workspace(row.tree.checkout.repo.workspace)?;
        let _repo = self.repo_lock(&row.tree.checkout)?;
        let _resource = self.registry.heavy()?;
        let (cmd, path, digest) = self.provider(&call.plan)?;
        if path != call.program || digest != call.digest {
            return Err(io::Error::other("CLI 程序已改变"));
        }
        let latest = self.registry.pipeline_path(&row.tree, &row.adapter.id)?;
        let mut record = call.plan.record().clone();
        let ws_dir = self.registry.folder(row.page.document.key.workspace);
        let history = ws_dir.join(format!("remote-{}.json", record.operation));
        write_json(&history, &record, false)?;
        crate::registry::prune_prefixed_files(&ws_dir, "remote-", ".json", 64, None, &history);
        write_json(&latest, &record, true)?;
        // 意图落盘后释放工作区锁，避免外部 CLI/网络调用阻塞其他操作；物理仓与重任务槽仍保持独占。
        drop(_guard);
        let ops_prefs = self
            .registry
            .load_app_prefs()
            .map(|p| p.ops)
            .unwrap_or_default();
        let (value, ok) = invoke(cmd, &record, &ops_prefs).unwrap_or((None, false));
        record.observe(value, ok);
        write_json(&history, &record, true)?;
        write_json(&latest, &record, true)
    }
}
