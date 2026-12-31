//! 持久化服务归属与人工保留。停止、清理及输入都再次核对原工作区。
mod system;
use super::{LocalRegistry, read_json, require_directory, trees::run, write_json};
use crate::LocalWorkspace;
use gitspace_application::{
    Registry,
    documents::Page,
    policy::Fingerprint,
    review::ReviewPort,
    services::{Launch, Stop, View, owner, specs},
    trees::{TreePort, task_for},
};
use gitspace_domain::{
    WorkspaceKey,
    services::{Instance, Spec},
    trees::Binding,
};
use std::{
    io,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use uuid::Uuid;

impl LocalRegistry {
    /// 本区只返回自己的实例。异常收据不能当成没有运行服务。
    fn instances(&self, key: WorkspaceKey) -> io::Result<Vec<Instance>> {
        require_directory(&self.folder(key))?;
        let records = match read_json::<Vec<Instance>>(&self.folder(key).join("instances.json")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
            r => r?,
        };
        if records.iter().any(|r| {
            r.owner.key.workspace != key
                || r.process
                    .as_ref()
                    .is_some_and(|p| p.pid <= 1 || p.pid != p.group)
        }) {
            return Err(io::Error::other("本区进程收据无效"));
        }
        Ok(records)
    }

    /// 活跃实例不能被截断。保留最近一批退出记录，仍不保留终端内容。
    fn record_instances(&self, key: WorkspaceKey, records: &mut Vec<Instance>) -> io::Result<()> {
        let mut excess = records
            .iter()
            .filter(|r| r.ended)
            .count()
            .saturating_sub(64);
        records.retain(|r| {
            if r.ended && excess > 0 {
                excess -= 1;
                false
            } else {
                true
            }
        });
        write_json(&self.folder(key).join("instances.json"), records, true)
    }
    /// 每次主动刷新读取 OS 事实。程序重启后无内存句柄，绝不发送命令。
    pub fn services(&self, key: WorkspaceKey) -> io::Result<Vec<View>> {
        let records = self.instances(key)?;
        let mut views = records
            .iter()
            .filter(|r| !r.ended)
            .map(system::observe)
            .collect::<io::Result<Vec<_>>>()?;
        let mut changed = true;
        while changed {
            changed = false;
            for i in 0..views.len() {
                if views[i].healthy
                    && views[i].instance.dependencies.values().any(|(id, port)| {
                        !views.iter().any(|v| {
                            v.instance.id == *id && v.instance.port == Some(*port) && v.healthy
                        })
                    })
                {
                    views[i].healthy = false;
                    views[i].note = "依赖端点已变化，请重新核对".into();
                    changed = true;
                }
            }
        }
        Ok(views)
    }
    /// 只有本区显式点选的实例可修改保留标志。验收期间不能解除保护。
    pub fn retain_instance(&self, old: &Instance) -> io::Result<()> {
        let key = old.owner.key.workspace;
        let _guard = self.lock_workspace(key)?;
        if self.load()?.active != Some(key) || old.keep && self.manual(key)? {
            return Err(io::Error::other("工作区或保护状态已变化"));
        }
        let mut records = self.instances(key)?;
        let current = records
            .iter_mut()
            .find(|r| *r == old && !r.ended)
            .ok_or_else(|| io::Error::other("原实例已变化"))?;
        current.keep = !old.keep;
        self.record_instances(key, &mut records)
    }
    /// 以范围预览为上限，按依赖逆序逐项核实退出。等待退出期间释放工作区锁，超时保留现场。
    pub fn stop_instances(&self, key: WorkspaceKey, plan: &Stop) -> io::Result<()> {
        let selected = {
            let _guard = self.lock_workspace(key)?;
            if self.load()?.active != Some(key) {
                return Err(io::Error::other("活动区已变"));
            }
            plan.check(&self.services(key)?, self.manual(key)?)?;
            plan.selected().to_vec()
        };
        for it in &selected {
            system::stop(it)?;
            let start = Instant::now();
            loop {
                if system::observe(it)?.instance.ended {
                    break;
                }
                if start.elapsed() > Duration::from_secs(3) {
                    return Err(io::Error::other("停止超时，未强制结束，请核对原进程"));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _guard = self.lock_workspace(key)?;
            let mut records = self.instances(key)?;
            if let Some(r) = records.iter_mut().find(|r| r.id == it.id) {
                r.ended = true
            }
            self.record_instances(key, &mut records)?;
        }
        Ok(())
    }
    /// 删除前调用，进程归属无法证明时保守保留现有树。
    pub(super) fn idle(&self, tree: &Binding) -> io::Result<()> {
        let key = tree.checkout.repo.workspace;
        if self.manual(key)? {
            return Err(io::Error::other("人工验收保护中，请保留任务树"));
        }
        for it in self
            .instances(key)?
            .iter()
            .filter(|r| !r.ended && r.owner.receipt == tree.receipt)
        {
            if !system::observe(it)?.instance.ended {
                return Err(io::Error::other(format!(
                    "服务或终端 {} 尚未确认退出，请到运维页核对",
                    it.name
                )));
            }
        }
        Ok(())
    }
}

impl LocalWorkspace {
    /// 启动预览时只试占端口，随即释放。用户决定期间不持资源锁或租约。
    pub fn preview_instance(&self, page: Arc<Page>, spec: Spec) -> io::Result<Launch> {
        let key = page.document.key.workspace;
        if self.registry.manual(key)? {
            return Err(io::Error::other("人工验收中不启动新进程"));
        }
        let number = if spec.terminal {
            None
        } else {
            Some(
                system::reserve(spec.fixed.unwrap_or_default())?
                    .local_addr()?
                    .port(),
            )
        };
        Launch::preview(self, page, spec, number, &self.registry.services(key)?)
    }
    /// 先写启动意图，再更新真实进程身份。重复确认不启动第二份。
    pub fn start_instance(&self, p: &Launch) -> io::Result<()> {
        let key = p.instance().owner.key.workspace;
        let _guard = self.registry.lock_workspace(key)?;
        let (task, _) = task_for(self, p.page(), &p.instance().owner.repo)?;
        let _repo = self.repo_lock(&task.primary)?;
        let _resource = self.registry.heavy()?;
        if self.registry.manual(key)? {
            return Err(io::Error::other("本区验收保护中"));
        }
        let views = self.registry.services(key)?;
        p.recheck(self, &views)?;
        let mut records = self.registry.instances(key)?;
        for r in &mut records {
            if views
                .iter()
                .any(|v| v.instance.id == r.id && v.instance.ended)
            {
                r.ended = true
            }
        }
        if records.iter().any(|r| r.id == p.instance().id)
            || records.iter().filter(|r| !r.ended).count() >= 32
        {
            return Err(io::Error::other("已批准过或本区实例数达到上限"));
        }
        // 独立操作号在退出记录轮换后也不能复用。
        let ws_dir = self.registry.folder(key);
        let stamp = ws_dir.join(format!("launch-{}.json", p.instance().id));
        write_json(&stamp, &p.instance().input, false)?;
        crate::registry::prune_prefixed_files(&ws_dir, "launch-", ".json", 64, None, &stamp);
        let ops_prefs = self
            .registry
            .load_app_prefs()
            .map(|p| p.ops)
            .unwrap_or_default();
        let (cmd_policy, extra_allowed) = gitspace_application::policy::PolicyStore::inputs(
            &self.registry,
            key,
            gitspace_application::policy::Source::Active,
        )
        .ok()
        .and_then(|inputs| {
            inputs
                .active
                .resolve_with_global(
                    Some(&inputs.global),
                    &p.instance().owner.repo,
                    None,
                    &gitspace_domain::discovery::Evidence::default(),
                    gitspace_domain::policy::DEFAULT_PROJECT_CEILING,
                )
                .ok()
        })
        .map(|eff| (eff.command_policy(), eff.extra_allowed_executables()))
        .unwrap_or((gitspace_domain::jobs::CommandPolicy::Strict, Vec::new()));
        let mut it = p.instance().clone();
        records.push(it.clone());
        self.registry.record_instances(key, &mut records)?;
        let idx = records.len() - 1;
        match system::spawn(
            p,
            &self.catalog.find(key)?.root.path,
            &ops_prefs,
            cmd_policy,
            &extra_allowed,
        ) {
            Err(e) => {
                records[idx].ended = true;
                self.registry.record_instances(key, &mut records)?;
                return Err(e);
            }
            Ok(proc) => it.process = Some(proc),
        }
        records[idx] = it.clone();
        if let Err(e) = self.registry.record_instances(key, &mut records) {
            let _ = system::stop(&it);
            return Err(e);
        }
        // 启动意图与进程身份已落盘，释放全部锁后再执行最长 10s 健康探测。
        drop(_resource);
        drop(_repo);
        drop(_guard);
        let start = Instant::now();
        loop {
            if let Err(e) = run::resources_with_prefs(&ops_prefs) {
                let _ = system::stop(&it);
                return Err(e);
            }
            let view = system::observe(&it)?;
            if view.instance.ended {
                return Err(io::Error::other("进程已退出，请刷新核对"));
            }
            if view.healthy || start.elapsed() >= Duration::from_secs(10) {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        Ok(())
    }
    /// 每次人工输入重新获取原需求和受管绑定。不得通过同名仓、旧页面或另一区的标签代输。
    pub fn terminal_line(&self, page: &Page, it: &Instance, line: &str) -> io::Result<()> {
        let key = it.owner.key.workspace;
        let _guard = self.registry.lock_workspace(key)?;
        let (task, _) = task_for(self, page, &it.owner.repo)?;
        let _repo = self.repo_lock(&task.primary)?;
        let journal = self.journal(&task.primary)?;
        let tree = journal
            .task(&task)?
            .ok_or_else(|| io::Error::other("原任务树已移除"))?;
        self.bound_root(&task.primary, &tree.checkout)?;
        if !it.terminal
            || it.ended
            || owner(tree)? != it.owner
            || self.registry.manual(key)?
            || !self.book(&task)?.protected.is_empty()
            || !self.registry.instances(key)?.contains(it)
            || !specs(self, page, &it.owner.repo)?.iter().any(|s| {
                s.name == it.name
                    && s.permitted
                    && s.terminal
                    && Fingerprint::of(s).is_ok_and(|v| v.0 == it.contract)
            })
        {
            return Err(io::Error::other("终端上下文、配置或权限已失效"));
        }
        system::send(it, line)
    }
}

impl LocalRegistry {
    /// 仅刷新当前工作区已经核对的实例输出，不主动发起网络探针。
    pub fn process_lines(&self, it: &Instance) -> io::Result<Vec<String>> {
        let key = it.owner.key.workspace;
        if self.load()?.active != Some(key) || !self.instances(key)?.contains(it) {
            return Err(io::Error::other("会话已失效"));
        }
        Ok(system::lines(it.id))
    }
}
