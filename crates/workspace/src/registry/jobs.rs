//! 本机任务调度。执行前占用物理仓与资源，开始记录在进程创建前落盘。
use super::{LocalRegistry, read_json, require_directory, trees::run, write_json};
use crate::LocalWorkspace;
use gitspace_application::{
    Registry,
    jobs::{Board, Plan, Record, Report, Root, inspect},
    policy::Fingerprint,
    trees::confirm_tree,
};
use gitspace_domain::{
    WorkspaceKey,
    jobs::{Job, Kind, State},
};
use std::{fs::File, io, path::PathBuf, time::SystemTime};

impl LocalRegistry {
    /// 所有 GitSpace 会话共用一个重任务槽位，不以锁文件是否存在判断。
    pub(super) fn heavy(&self) -> io::Result<File> {
        Self::exclusive(&self.directory().join("heavy.lock"))
            .map_err(|e| io::Error::other(format!("重任务资源不可用 · {e}")))
    }
    /// 人工验收保护不随视图切换或应用退出清空。
    pub fn manual(&self, key: WorkspaceKey) -> io::Result<bool> {
        require_directory(&self.folder(key))?;
        match read_json(&self.folder(key).join("manual.json")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            r => r,
        }
    }
    /// 仅在用户显式切换、旧值和活动工作区仍相同时提交。
    pub fn protect_acceptance(&self, key: WorkspaceKey, before: bool) -> io::Result<()> {
        let _guard = self.lock_workspace(key)?;
        if self.load()?.active != Some(key) || self.manual(key)? != before {
            return Err(io::Error::other("验收保护或活动工作区已经更新"));
        }
        write_json(&self.folder(key).join("manual.json"), &!before, true)
    }

    /// 工作区、建树收据和图 ID 共同确定最近一次执行。
    fn result_path(&self, tree: &gitspace_domain::trees::Binding, id: &str) -> io::Result<PathBuf> {
        let folder = self.folder(tree.checkout.repo.workspace);
        require_directory(&folder)?;
        let key = Fingerprint::of(&(tree.receipt, id))?;
        Ok(folder.join(format!("job-{}.json", key.0)))
    }
    /// 历史收据必须仍指向同一树。输入差异由展示及门禁分别判断。
    pub fn job_record(&self, root: &Root, id: &str) -> io::Result<Option<Record>> {
        self.tree_job(&root.binding, id)
    }
    /// 清理后仍可按建树收据复查最后一份证据。
    pub(super) fn tree_job(
        &self,
        tree: &gitspace_domain::trees::Binding,
        id: &str,
    ) -> io::Result<Option<Record>> {
        match read_json::<Record>(&self.result_path(tree, id)?) {
            Ok(r) if r.tree == tree.receipt && r.id == id => Ok(Some(r)),
            Ok(_) => Err(io::Error::other("任务收据身份不符")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    /// 异常中断只能由用户核对后标为未通过，不能补造成功事实。
    pub fn dismiss_job(&self, board: &Board, record: &Record) -> io::Result<()> {
        let _guard = self.lock_workspace(board.page.document.key.workspace)?;
        let job = board
            .graph
            .get(&record.id)
            .ok_or_else(|| io::Error::other("任务已移除"))?;
        let root = &board.roots[&job.repo];
        if self.load()?.active != Some(board.page.document.key.workspace)
            || !matches!(record.state, State::Unknown(_) | State::Running)
            || self.job_record(root, &record.id)?.as_ref() != Some(record)
        {
            return Err(io::Error::other("该结果已变化"));
        }
        let mut updated = record.clone();
        updated.state = State::Failed("人工核对后结束，未证明通过".into());
        write_json(
            &self.result_path(&root.binding, &record.id)?,
            &updated,
            true,
        )
    }
}

impl LocalWorkspace {
    /// 先核对显示内容，再独占操作号，重复批准没有命令副作用。
    pub fn execute_jobs(&self, plan: &Plan) -> io::Result<Report> {
        let page = &plan.board().page;
        let key = page.document.key.workspace;
        {
            let _guard = self.registry.lock_workspace(key)?;
            plan.recheck(self, self.registry.manual(key)?)?;
            for (id, record) in plan.reuse() {
                let root = &plan.board().roots[&plan.board().graph[id].repo];
                if self.registry.job_record(root, id)?.as_ref() != Some(record) {
                    return Err(io::Error::other("计划复用的收据已变化"));
                }
            }
            let path = self
                .registry
                .folder(key)
                .join(format!("run-{}.json", plan.operation()));
            write_json(&path, &(plan.digest(), plan.order()), false)?;
        }
        let mut report = Report::default();
        report.states = plan.schedule(|id, job, root| {
            if self.check_cancelled().is_err() {
                return Ok(State::Cancelled);
            }
            if job.kind == Kind::Install {
                let Some(tree) = root.install.as_ref() else {
                    return Ok(State::Unknown("安装计划失效".into()));
                };
                return Ok(match confirm_tree(self, tree) {
                    Ok(_) => State::Passed,
                    Err(e) => State::Failed(e.to_string()),
                });
            }
            let execution = self.run_job(plan, id, job, root);
            match execution {
                Ok((record, log)) => {
                    let state = record.state.clone();
                    report.records.insert(id.into(), record);
                    report.output.insert(id.into(), log);
                    Ok(state)
                }
                Err(e) => Ok(State::Unknown(e.to_string())),
            }
        })?;
        Ok(report)
    }

    /// 每个任务重新核对文件和版本，分离命令退出与输入漂移，避免将旧测试记在新源码上。
    fn run_job(
        &self,
        plan: &Plan,
        id: &str,
        job: &Job,
        root: &Root,
    ) -> io::Result<(Record, Vec<String>)> {
        let page = &plan.board().page;
        let key = page.document.key.workspace;
        let _guard = self.registry.lock_workspace(key)?;
        let _repo = self.repo_lock(&root.binding.checkout)?;
        let _resource = self.registry.heavy()?;
        let workspace = &self.catalog.find(key)?.root.path;
        let check = || -> io::Result<()> {
            if self.registry.manual(key)? != plan.board().manual {
                return Err(io::Error::other("验收保护已变化"));
            }
            let (now, jobs) = inspect(self, page.clone(), &job.repo)?;
            if !now.ready
                || now.input != root.input
                || now.cwd != root.cwd
                || jobs.get(id) != Some(job)
                || !job.permitted
            {
                return Err(io::Error::other("任务输入已变化，请刷新后重新预览"));
            }
            Ok(())
        };
        check()?;
        let path = self.registry.result_path(&root.binding, id)?;
        if self
            .registry
            .job_record(root, id)?
            .is_some_and(|r| matches!(r.state, State::Running | State::Unknown(_)))
        {
            return Err(io::Error::other("上一次执行结果未核对，禁止重跑"));
        }
        let mut record = Record {
            proof: root.proof.clone(),
            tests: None,
            operation: plan.operation(),
            id: id.into(),
            tree: root.binding.receipt,
            input: root.input.clone(),
            digest: plan.digest().clone(),
            state: State::Running,
            started: SystemTime::now(),
            millis: 0,
            locations: vec![],
        };
        let ws_dir = self.registry.folder(key);
        let archive = ws_dir.join(format!(
            "run-{}-{}.json",
            record.operation,
            Fingerprint::of(&id)?.0
        ));
        write_json(&archive, &record, false)?;
        crate::registry::prune_prefixed_files(&ws_dir, "run-", ".json", 64, None, &archive);
        write_json(&path, &record, true)?;
        // 意图与运行态落盘后立即释放工作区锁，避免长命令阻塞文档/其他仓库；物理仓与重任务槽仍保持独占。
        drop(_guard);
        let mut lines = vec![];
        let start = std::time::Instant::now();
        let ops_prefs = self
            .registry
            .load_app_prefs()
            .map(|p| p.ops)
            .unwrap_or_default();
        record.state = match run::execute_with_prefs(
            &root.cwd,
            workspace,
            &job.args,
            self.cancel.flag(),
            &ops_prefs,
        ) {
            Ok(result) => {
                if matches!(result.state, State::Unknown(_)) {
                    self.cancel()
                }
                record.locations = result.locations;
                lines = result.lines;
                if job.kind == Kind::Test {
                    record.tests = gitspace_application::jobs::Counts::parse(&lines);
                }
                if result.state.passed() && check().is_err() {
                    State::Unknown("运行后输入发生变化，需重新核验".into())
                } else if job.kind == Kind::Test
                    && result.state.passed()
                    && !record.tests.is_some_and(|c| c.passed > 0 && c.failed == 0)
                {
                    State::Failed("进程已退出，未解析到有效通过数、无已执行用例或存在失败".into())
                } else {
                    result.state
                }
            }
            Err(e) => State::Failed(e.to_string()),
        };
        record.millis = start.elapsed().as_millis().try_into().unwrap_or(u64::MAX);
        write_json(&archive, &record, true)?;
        write_json(&path, &record, true)?;
        Ok((record, lines))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::tests::synthetic;
    use gitspace_application::Catalog;
    /// 资源锁跨适配器互斥，验收标记重开后仍有效。测试只调用临时登记。
    #[test]
    fn resource_and_acceptance_are_not_per_window() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().join("native");
        let db = LocalRegistry::at(base.clone());
        let second = LocalRegistry::at(base);
        let profile = synthetic(&temp.path().join("a"));
        let key = profile.workspace.key;
        let next = Catalog {
            active: Some(key),
            workspaces: vec![profile.workspace.clone()],
        };
        db.publish(&Catalog::default(), &next, Some(&profile))?;
        let guard = db.heavy()?;
        assert!(second.heavy().is_err());
        drop(guard);
        assert!(second.heavy().is_ok());
        assert!(!db.manual(key)?);
        db.protect_acceptance(key, false)?;
        assert!(second.manual(key)?);
        assert!(second.protect_acceptance(key, false).is_err());
        second.protect_acceptance(key, true)?;
        assert!(!db.manual(key)?);
        Ok(())
    }
    /// 日志不保留控制序列及常见敏感标识。
    #[test]
    fn logs_do_not_echo_secret_lines() {
        for s in [
            "Bearer fixture",
            "api_key=fixture",
            "https://invalid.local",
            "cookie=text",
            "\x1b[1mred",
        ] {
            assert!(run::safe_line(s).is_none())
        }
        assert!(run::safe_line("src/demo.rs:2:1 error").is_some());
    }
}
