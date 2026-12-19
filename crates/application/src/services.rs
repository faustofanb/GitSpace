//! 服务预览和停止范围。只有当前登记、本轮检出及显式批准可以进入运行适配器。
use crate::{
    documents::Page, invalid, jobs, policy::Fingerprint, review::ReviewPort, trees::task_for,
};
use gitspace_domain::{
    services::{self, Instance, Owner, Spec},
    trees::Binding,
};
use std::{collections::BTreeMap, io, path::PathBuf, sync::Arc, time::SystemTime};
use uuid::Uuid;

/// 运行时观察，不从进程存在推断探针已通过。
#[derive(Debug, Clone)]
pub struct View {
    /// 原始收据。
    pub instance: Instance,
    /// 仍持有未回收的本人进程句柄且各项身份一致。
    pub owned: bool,
    /// 进程及声明的探针均通过。
    pub healthy: bool,
    /// 当前视图的有限文本。
    pub lines: Vec<String>,
    /// 人工可读的诊断。
    pub note: String,
}

/// 检出身份摘要使同路径重建的任务树不能接管旧终端。
pub fn owner(tree: &Binding) -> io::Result<Owner> {
    let task = tree
        .owner
        .as_ref()
        .ok_or_else(|| invalid("进程必须绑定任务树"))?;
    Ok(Owner {
        key: task.key.clone(),
        round: task.round,
        receipt: tree.receipt,
        binding: Fingerprint::of(tree)?.0,
        repo: task
            .primary
            .relative_path
            .to_str()
            .ok_or_else(|| invalid("仓名无法表示"))?
            .into(),
    })
}

/// 只组装已启用的本轮策略，不读取仓内进程配置文件。
pub fn specs(port: &impl ReviewPort, page: &Page, repo: &str) -> io::Result<Vec<Spec>> {
    let (_, policy) = task_for(port, page, repo)?;
    services::specs(repo, &policy.repositories()[0].proposed).map_err(invalid)
}

/// 可预览的执行输入，不将程序参数写入收据。
#[derive(Clone, Debug)]
pub struct Launch {
    page: Arc<Page>,
    spec: Spec,
    proposed: Instance,
    cwd: PathBuf,
    created: SystemTime,
}

/// 在指定作用域内组装依赖端口。必须唯一、受管、已通过探针且仍是同一绑定。
pub fn resolve(
    spec: &Spec,
    scope: &Owner,
    active: &[View],
) -> io::Result<BTreeMap<String, (Uuid, u16)>> {
    let mut vars = BTreeMap::new();
    for (var, id) in &spec.depends {
        let mut matches = active.iter().filter(|v| v.instance.endpoint_for(scope, id));
        let v = matches
            .next()
            .filter(|v| v.healthy && v.owned)
            .ok_or_else(|| invalid(format!("请先启动并核对依赖 · {id}")))?;
        if matches.next().is_some() {
            return Err(invalid("依赖端口存在多个来源"));
        }
        vars.insert(
            var.clone(),
            (
                v.instance.id,
                v.instance.port.ok_or_else(|| invalid("缺少依赖端口"))?,
            ),
        );
    }
    Ok(vars)
}
impl Launch {
    /// 在当前计划中固定动态端口与每个依赖的原实例。
    pub fn preview(
        port: &impl ReviewPort,
        page: Arc<Page>,
        spec: Spec,
        number: Option<u16>,
        views: &[View],
    ) -> io::Result<Self> {
        if !spec.permitted
            || !specs(port, &page, &spec.repo)?.contains(&spec)
            || spec.terminal != number.is_none()
            || number.is_some_and(|p| p < 1024 || spec.fixed.is_some_and(|fixed| p != fixed))
        {
            return Err(invalid("命令未获授权或端口规则已变化"));
        }
        let (root, _) = jobs::inspect(port, page.clone(), &spec.repo)?;
        if root.protected && spec.terminal {
            return Err(invalid("暂存内容受保护，禁止新开交互终端"));
        }
        if !root.ready {
            return Err(invalid("请先完成任务树的初始化"));
        }
        let scope = owner(&root.binding)?;
        if views.iter().any(|v| {
            let it = &v.instance;
            !it.ended
                && ((!spec.terminal && !it.terminal && it.owner == scope && it.name == spec.name)
                    || number.is_some() && it.port == number)
        }) {
            return Err(invalid("服务或端口已有实例，请先核对原进程"));
        }
        let dependencies = resolve(&spec, &scope, views)?;
        for (id, _) in dependencies.values() {
            let v = views
                .iter()
                .find(|v| v.instance.id == *id)
                .ok_or_else(|| invalid("依赖失效"))?;
            let (task, _) = task_for(port, &page, &v.instance.owner.repo)?;
            let journal = port.journal(&task.primary)?;
            let tree = journal
                .task(&task)?
                .ok_or_else(|| invalid("依赖任务树已释放"))?;
            if owner(tree)? != v.instance.owner {
                return Err(invalid("依赖已经换树"));
            }
        }
        let input = Fingerprint::of(&(&spec, &page.version, &root.input, &dependencies, number))?.0;
        let proposed = Instance {
            id: Uuid::new_v4(),
            owner: scope,
            name: spec.name.clone(),
            terminal: spec.terminal,
            probe: spec.probe.clone(),
            port: number,
            dependencies,
            input,
            contract: Fingerprint::of(&spec)?.0,
            process: None,
            ended: false,
            keep: false,
        };
        Ok(Self {
            page,
            spec,
            proposed,
            cwd: root.cwd,
            created: SystemTime::now(),
        })
    }
    /// 核对确认期间发生的进程、依赖、源码及配置变化。
    pub fn recheck(&self, port: &impl ReviewPort, views: &[View]) -> io::Result<()> {
        let now = Self::preview(
            port,
            self.page.clone(),
            self.spec.clone(),
            self.proposed.port,
            views,
        )?;
        if !self.created.elapsed().is_ok_and(|v| v.as_secs() < 300)
            || self.cwd != now.cwd
            || self.proposed.input != now.proposed.input
        {
            return Err(invalid("计划过期或运行上下文变化"));
        }
        Ok(())
    }
    /// 原文供适配器取得登记锁。
    pub fn page(&self) -> &Page {
        &self.page
    }
    /// 本次实例。
    pub fn instance(&self) -> &Instance {
        &self.proposed
    }
    /// 来源与参数。
    pub fn spec(&self) -> &Spec {
        &self.spec
    }
    /// 由受管检出解析的路径。
    pub fn cwd(&self) -> &std::path::Path {
        &self.cwd
    }
    /// 只替换声明的端口占位符，不作 shell 或通用环境展开。
    pub fn args(&self) -> Vec<String> {
        self.spec
            .args
            .iter()
            .map(|s| {
                self.proposed
                    .port
                    .map(|n| s.replace("{port}", &n.to_string()))
                    .unwrap_or_else(|| s.clone())
            })
            .collect()
    }
}

/// 作用域停止计划只包括指定需求本轮或指定的单个实例。
#[derive(Clone, Debug)]
pub struct Stop {
    /// 将停止的精确实例。
    selected: Vec<Instance>,
    /// 未获准停止的项目。
    excluded: Vec<Instance>,
    created: SystemTime,
}
impl Stop {
    /// 任何保留、失联或已被其他未停止服务引用的实例均排除在外。
    pub fn plan(views: &[View], target: &Instance, all: bool, manual: bool) -> Self {
        let (mut selected, mut excluded): (Vec<_>, Vec<_>) = views
            .iter()
            .filter(|v| {
                let it = &v.instance;
                !it.ended
                    && it.owner.key == target.owner.key
                    && it.owner.round == target.owner.round
                    && (all || it.id == target.id)
            })
            .partition(|v| v.owned && !manual && !v.instance.keep);
        while let Some(i) = selected.iter().position(|v| {
            views.iter().any(|other| {
                !other.instance.ended
                    && !selected.iter().any(|s| s.instance.id == other.instance.id)
                    && other
                        .instance
                        .dependencies
                        .values()
                        .any(|(id, _)| *id == v.instance.id)
            })
        }) {
            excluded.push(selected.remove(i));
        }
        Self {
            selected: selected
                .into_iter()
                .rev()
                .map(|v| v.instance.clone())
                .collect(),
            excluded: excluded.into_iter().map(|v| v.instance.clone()).collect(),
            created: SystemTime::now(),
        }
    }
    /// 逆启动顺序先处理依赖方。
    pub fn selected(&self) -> &[Instance] {
        &self.selected
    }
    /// 确认前列出受保护和不可核实的项目。
    pub fn excluded(&self) -> &[Instance] {
        &self.excluded
    }
    /// 只核准原集合，不能把新启动的服务带进原计划。
    pub fn check(&self, views: &[View], manual: bool) -> io::Result<()> {
        if manual
            || self.selected.is_empty()
            || !self.created.elapsed().is_ok_and(|t| t.as_secs() < 300)
            || self
                .selected
                .iter()
                .any(|it| !views.iter().any(|v| v.owned && v.instance == *it))
            || views.iter().any(|v| {
                !v.instance.ended
                    && !self.selected.contains(&v.instance)
                    && v.instance
                        .dependencies
                        .values()
                        .any(|(id, _)| self.selected.iter().any(|s| s.id == *id))
            })
        {
            return Err(invalid("进程归属、依赖或保护状态已改变"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitspace_domain::{WorkspaceKey, documents::DocKey, services::Process};

    /// 只合成归属记录，不创建真实进程、终端或工作树。
    fn instance(name: &str, number: u16) -> View {
        View {
            instance: Instance {
                id: Uuid::new_v4(),
                owner: Owner {
                    key: DocKey {
                        workspace: WorkspaceKey(Uuid::nil()),
                        id: "T1".into(),
                    },
                    round: 2,
                    receipt: Uuid::new_v4(),
                    binding: "fixture".into(),
                    repo: "a".into(),
                },
                name: name.into(),
                terminal: false,
                probe: "tcp".into(),
                port: Some(number),
                dependencies: BTreeMap::new(),
                input: "example".into(),
                contract: "example".into(),
                process: Some(Process {
                    pid: 42,
                    group: 42,
                    birth: "start".into(),
                }),
                ended: false,
                keep: false,
            },
            owned: true,
            healthy: true,
            lines: vec![],
            note: String::new(),
        }
    }

    /// PID 重用、丢失句柄和进程组漂移均不可停止。
    #[test]
    fn ownership_requires_live_child_and_matching_birth() {
        let it = instance("one", 5020).instance;
        let Some(mut p) = it.process.clone() else {
            panic!("缺少测试进程")
        };
        assert!(it.owned(Some(&p), Some(42)));
        assert!(!it.owned(Some(&p), None));
        p.birth = "later".into();
        assert!(!it.owned(Some(&p), Some(42)));
        p.birth = "start".into();
        p.group = 43;
        assert!(!it.owned(Some(&p), Some(42)));
    }

    /// 端口按同区、同需求、同轮次传播。探针未过、重名服务和旧轮都不可用。
    #[test]
    fn propagate_only_verified_endpoints() -> io::Result<()> {
        let api = instance("api", 5320);
        let web = instance("web", 6012);
        let spec = Spec {
            repo: "b".into(),
            name: "web".into(),
            args: vec!["web-tool".into()],
            terminal: false,
            fixed: None,
            probe: "tcp".into(),
            depends: BTreeMap::from([("API_URL".into(), "a::api".into())]),
            permitted: true,
            trace: vec![],
        };
        let run = |views: &[View]| resolve(&spec, &web.instance.owner, views);
        assert_eq!(
            run(std::slice::from_ref(&api))?["API_URL"],
            (api.instance.id, 5320)
        );
        assert!(run(&[api.clone(), api.clone()]).is_err());
        let mut old = api.clone();
        old.instance.owner.round -= 1;
        assert!(run(std::slice::from_ref(&old)).is_err());
        old.instance.owner.round += 1;
        old.instance.owner.key.workspace = WorkspaceKey(Uuid::new_v4());
        assert!(run(&[old]).is_err());
        let mut bad = api;
        bad.healthy = false;
        assert!(run(&[bad]).is_err());
        Ok(())
    }

    /// 保留依赖方必须保留整个前置链。另一轮、失联进程和新产生的依赖不可误伤。
    #[test]
    fn stop_excludes_protected_and_rechecks_dependencies() {
        let api = instance("api", 5001);
        let mut web = instance("web", 5002);
        web.instance
            .dependencies
            .insert("API_URL".into(), (api.instance.id, 5001));
        let mut old = instance("web", 5003);
        old.instance.owner.round = 1;
        let mut lost = instance("lost", 5004);
        lost.owned = false;
        let views = vec![api.clone(), web.clone(), old, lost];
        let all = Stop::plan(&views, &api.instance, true, false);
        assert_eq!(all.selected(), [web.instance.clone(), api.instance.clone()]);
        assert_eq!(all.excluded().len(), 1);
        assert!(all.check(&views, true).is_err());
        assert!(
            Stop::plan(&views, &api.instance, false, false)
                .selected()
                .is_empty()
        );
        web.instance.keep = true;
        let protected = [api.clone(), web];
        assert!(all.check(&protected, false).is_err());
        assert!(
            Stop::plan(&protected, &api.instance, true, false)
                .selected()
                .is_empty()
        );
    }
}
