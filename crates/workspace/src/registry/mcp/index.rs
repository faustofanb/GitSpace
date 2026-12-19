//! 独立 CodeGraph CLI 只读查询。绝不执行 init、index、sync 或启动守护进程。
use super::super::{review::working, trees::run};
use super::*;
use gitspace_application::{
    editor::{self, EditorPort},
    mcp::index::{gap, location, single, symbol},
    trees::TreePort,
};
use gitspace_domain::history::Side;
use std::{
    collections::BTreeSet,
    io::Read,
    path::PathBuf,
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

/// 统一收敛外置程序诊断，避免透出绝对路径之外的 CLI 输出。
fn missing() -> io::Error {
    io::Error::other("独立索引或已绑定检出不可用")
}

/// 无 shell，禁止在线安装、守护、遥测和超时后后台运行。超限不尝试解析残缺 JSON。
fn cli(root: &Path, workspace: &Path, action: &str, name: Option<&str>) -> io::Result<Value> {
    let mut cmd = run::command(root, workspace, &["codegraph".into()])?;
    cmd.env("CODEGRAPH_NO_DOWNLOAD", "1")
        .env("CODEGRAPH_NO_DAEMON", "1")
        .env("DO_NOT_TRACK", "1")
        .arg(action);
    if let Some(s) = name {
        cmd.args([s, "--limit", "20", "--path"]);
    }
    let mut child = cmd.arg(root).arg("--json").stdout(Stdio::piped()).spawn()?;
    let stdout = child.stdout.take().ok_or_else(missing)?;
    let output = thread::spawn(move || {
        let mut bytes = vec![];
        stdout.take(262145).read_to_end(&mut bytes)?;
        Ok::<_, io::Error>(bytes)
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return Err(missing()),
            Ok(None) if start.elapsed() < Duration::from_secs(6) && run::resources().is_ok() => {
                thread::sleep(Duration::from_millis(120))
            }
            _ => {
                run::terminate(&mut child);
                return Err(missing());
            }
        }
    }
    let raw = output.join().map_err(|_| missing())??;
    if raw.len() > 262144 {
        return Err(missing());
    }
    Ok(serde_json::from_slice(&raw)?)
}

/// 不跟随软链或使用主仓共享的索引。未初始化时直接降级，避免父目录自动发现。
fn ready(root: &Path) -> bool {
    let index = root.join(".codegraph");
    index.symlink_metadata().is_ok_and(|m| m.is_dir())
        && index.canonicalize().is_ok_and(|p| p == index)
        && index
            .join("codegraph.db")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
        && [
            "codegraph.db-wal",
            "codegraph.db-shm",
            "codegraph.db-journal",
        ]
        .iter()
        .all(|f| match index.join(f).symlink_metadata() {
            Ok(m) => m.is_file(),
            Err(e) => e.kind() == io::ErrorKind::NotFound,
        })
}

/// 对每处命中从当前任务树读取原行，限制总扫描量和敏感文件。
struct Files<'a> {
    root: &'a Path,
    allowed: &'a BTreeSet<PathBuf>,
    limit: usize,
}
impl Files<'_> {
    /// 每次查询均重新核对是否为受管 Git 文件，不泄露其他命中。
    fn read(&self, p: &Path) -> Option<String> {
        if !self.allowed.contains(p)
            || self.root.join(p).symlink_metadata().ok()?.len() > self.limit as u64
        {
            return None;
        }
        let (bytes, normal) = working(self.root, p).ok()?;
        if !normal || !snapshot_allowed(p, &bytes, self.limit) {
            return None;
        }
        String::from_utf8(bytes).ok()
    }
    /// 图谱只提供位置，绝不把缓存的代码片段直接交给客户端。
    fn hit(&self, v: &Value, kind: &str) -> Option<Value> {
        let (p, line, name) = location(v)?;
        let text = self.read(&p)?;
        let snippet = text.lines().nth(line - 1)?;
        if !snippet.contains(&name) {
            return None;
        }
        Some(
            json!({"kind":kind,"symbol":name,"path":p,"line":line,"source":snippet.chars().take(240).collect::<String>()}),
        )
    }
    /// 先查未提交路径。字面命中不等于调用关系。达到文件、字节或条数上限即标记缺口。
    fn fallback(&self, query: &str, dirty: &BTreeSet<PathBuf>) -> Value {
        let mut total = 0;
        let mut skipped = 0;
        let mut rows = vec![];
        let mut checked = 0;
        for p in dirty
            .intersection(self.allowed)
            .chain(self.allowed.difference(dirty))
            .take(512)
        {
            if total >= 8 * 1024 * 1024 || rows.len() >= 20 {
                break;
            }
            checked += 1;
            let Some(text) = self.read(p) else {
                skipped += 1;
                continue;
            };
            total += text.len();
            for (i, line) in text
                .lines()
                .enumerate()
                .filter(|(_, line)| line.contains(query))
                .take(20 - rows.len())
            {
                rows.push(json!({"kind":"literal","path":p,"line":i+1,"source":line.chars().take(240).collect::<String>()}));
            }
        }
        json!({"mode":"source","results":rows,"skipped":skipped,"examined":checked,"eligible":self.allowed.len(),"limited":checked<self.allowed.len()||skipped>0||rows.len()>=20})
    }

    /// 只对精确且唯一的定义查询上下游，再次核实覆盖状态。
    fn graph(&self, workspace: &Path, name: &str, status: &Value) -> io::Result<Value> {
        let matches = cli(self.root, workspace, "query", Some(name))?;
        if !single(&matches, name) {
            return Err(missing());
        }
        let node = matches
            .as_array()
            .and_then(|r| r.iter().find(|r| r["node"]["name"] == name))
            .ok_or_else(missing)?;
        let mut rows = vec![self.hit(&node["node"], "definition").ok_or_else(missing)?];
        let mut limited = false;
        for action in ["callers", "callees"] {
            let result = cli(self.root, workspace, action, Some(name))?;
            if result["symbol"] != name {
                return Err(missing());
            }
            let entries = result[action].as_array().ok_or_else(missing)?;
            limited |= entries.len() >= 20;
            for item in entries.iter().take(20) {
                rows.push(self.hit(item, action).ok_or_else(missing)?)
            }
        }
        if !ready(self.root) || &cli(self.root, workspace, "status", None)? != status {
            return Err(missing());
        }
        Ok(json!({"mode":"codegraph","results":rows,"limited":limited}))
    }
}
impl Current {
    /// 读取 Git 的实际提交和改动。基线、索引时间和未提交覆盖分别返回。
    pub(super) fn lookup(&self, query: Option<&str>) -> io::Result<Value> {
        if query.is_some_and(|s| !symbol(s)) {
            return Err(missing());
        }
        let _slot = self.port.registry.heavy()?;
        run::resources()?;
        let scope = editor::scope(&self.port, self.page.clone(), &self.scope.repo)?;
        if Fingerprint::of(&scope.tree)? != self.scope.binding {
            return Err(missing());
        }
        let workspace = &self.port.catalog().find(self.scope.workspace)?.root.path;
        let root = &scope.tree.location.path;
        let paths = self.port.paths(&scope)?;
        let facts = self.port.facts(&scope.tree, &self.scope.policy)?;
        let dirty = facts
            .changes
            .iter()
            .filter(|c| !matches!(c.side, Side::Commit { .. }))
            .map(|c| c.path.clone())
            .collect::<BTreeSet<_>>();
        let status = if ready(root) {
            cli(root, workspace, "status", None).unwrap_or_default()
        } else {
            Value::Null
        };
        let mut reason = gap(root, &status, dirty.len());
        let mut hits = Value::Null;
        if let Some(name) = query {
            let files = Files {
                root,
                allowed: &paths,
                limit: self.limit.min(512 * 1024),
            };
            if reason.is_none() {
                match files.graph(workspace, name, &status) {
                    Ok(data) => hits = data,
                    Err(_) => reason = Some("同名、位置无法复核或索引发生变化"),
                }
            }
            if reason.is_some() {
                hits = files.fallback(name, &dirty)
            }
        }
        if self.port.facts(&scope.tree, &self.scope.policy)? != facts
            || self.port.paths(&scope)? != paths
        {
            return Err(missing());
        }
        let indexed = status["lastIndexed"].as_str().filter(|s| {
            s.len() <= 40
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || b"-:.TZ".contains(&b))
        });
        Ok(
            json!({"root":root,"branch":scope.tree.branch,"base":scope.tree.base,"head":facts.stamp.head,"indexed_at":indexed,"indexed_commit":null,"uncommitted":dirty.len(),"gap":reason,"data":hits}),
        )
    }
}
impl LocalRegistry {
    /// 桌面覆盖状态使用同样的实际任务树与策略，查询本身不签发外部凭据。
    pub fn coverage(&self, entry: &WorkspaceRef, target: &Target) -> io::Result<String> {
        let c = Current::read(self, entry, &target.id, &target.repo)?;
        if c.scope.round != target.round || c.page.version != target.version {
            return Err(missing());
        }
        let result = c.lookup(None)?;
        Ok(format!(
            "{} · {} · HEAD {} · 索引 {} · 未提交 {} · {}",
            result["root"].as_str().unwrap_or("未知"),
            result["branch"].as_str().unwrap_or("未知"),
            result["head"],
            result["indexed_at"].as_str().unwrap_or("未知"),
            result["uncommitted"],
            result["gap"]
                .as_str()
                .unwrap_or("当前文件无待同步项，索引提交号未知")
        ))
    }
}
