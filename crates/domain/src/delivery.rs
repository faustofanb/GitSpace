//! 交付门禁、分轨验证与多目标核销。领域判定只依赖已经取得的事实。
mod dod;
use crate::{
    history::{Change, Oid},
    policy::Effective,
};
pub use dod::{DoDChecklist, DoDInput, DoDItem, GateStatus, SuggestedAction, evaluate_dod};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// 正文分类须同时核对路径、标题和说明，不能仅按关键词跳过。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Track {
    /// 已核实可交付。
    Business,
    /// 经人工确认的纯测试。
    Tests,
    /// 人工声明的非本轮来源。
    Foreign,
}
impl Track {
    /// 供分类和矩阵使用。
    pub fn label(self) -> &'static str {
        match self {
            Self::Business => "业务",
            Self::Tests => "测试",
            Self::Foreign => "非本轮",
        }
    }
}

/// 一次手工记录的真实类别。没有结果和通过是互斥的。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResultKind {
    /// 未运行。
    Skipped,
    /// 仅编译。
    Built,
    /// 执行的测试数量，允许记录零用例。
    Tests(u32),
    /// 人工验收通过。
    Human,
    /// 失败，进入返工。
    Failed,
}
impl ResultKind {
    /// 原始结果在证据历史中保留。
    pub fn label(self) -> String {
        match self {
            Self::Skipped => "未运行".into(),
            Self::Built => "仅编译".into(),
            Self::Tests(0) => "零用例，未通过验收".into(),
            Self::Tests(n) => format!("通过 {n} 项测试"),
            Self::Human => "人工验收通过".into(),
            Self::Failed => "失败，打回实施".into(),
        }
    }
}

/// 只保存操作者给出的范围、证据与验证输入的版本。日志正文不复制进主记录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    /// 由工具导入时保留节点与实际执行号，旧人工记录不增加字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<(String, Uuid)>,
    /// 语义索引、绑定、配置与原文的组合。
    pub input: String,
    /// 所在送验批次。
    pub attempt: Uuid,
    /// 工具或人工结果。
    pub kind: ResultKind,
    /// 范围、来源和未验项。
    pub detail: String,
}

/// 经确认的来源关联，外部提交不能自动成为本人可撤回提交。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    /// 完整对象名。
    pub oid: Oid,
    /// 单轨归属。
    pub track: Track,
    /// 是否由本应用在该任务下创建。
    pub owned: bool,
    /// 人工归属或排除理由。
    pub reason: String,
}

/// 已确认结果对应的目标版本。外部移动后必须重新核实。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mapping {
    /// 源对象。
    pub source: Oid,
    /// 目标上的实际成果。
    pub applied: Option<Oid>,
    /// 最近核准的目标分支尖端。
    pub checked: Oid,
    /// 排除或确认依据。
    pub reason: String,
    /// 当前目标最后一次核对时刻。
    pub at: u64,
}

/// 仅承认由本次操作触发的未完成优选。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conflict {
    /// 启动优选的操作号。
    pub operation: Uuid,
    /// 原目标。
    pub before: Oid,
    /// 优选来源。
    pub source: Oid,
    /// 三方文件和已录入的解决状态。
    pub paths: BTreeSet<PathBuf>,
}

/// 每仓目标独立，可追加但不能静默移除。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    /// 带版本和排除理由的映射。
    pub results: Vec<Mapping>,
    /// 当前仓当前目标拥有的冲突。
    pub conflict: Option<Conflict>,
}

/// 清理保留分支、检出身份和末次版本。路径消失不产生本记录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finish {
    /// 保留的任务分支。
    pub branch: String,
    /// 分支清理时的尖端。
    pub head: Oid,
    /// 原绑定。
    pub receipt: Uuid,
    /// 只有实际移除成功才为真。
    pub removed: bool,
    /// 人工确认和本地材料处置说明。
    pub reason: String,
}

/// 单仓核对台账，保留送验和打回历史。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    /// 当前送验输入。
    pub input: String,
    /// 当前验收批次。
    pub attempt: Option<Uuid>,
    /// 历史记录。
    pub evidence: Vec<Evidence>,
    /// 按任务归属确认的来源。
    pub sources: Vec<Source>,
    /// 必选目标集合。
    pub targets: BTreeMap<String, Target>,
    /// 无交付目标时须显式说明。
    pub local_only: Option<String>,
    /// 成功清理的证据。
    pub finish: Option<Finish>,
}

/// 嵌在需求主记录的受管字段。每次修改都引用一笔独立校验的操作。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flow {
    /// 当前主记录最后操作。
    pub operation: Uuid,
    /// 每仓独立的候选、审批和交付结果。
    pub repos: BTreeMap<String, Ledger>,
    /// 明确事件与结果，供人阅读的历史。
    pub log: Vec<String>,
}

/// 实际基线以后的有序来源。合并、空补丁和内容混合不得自动放行。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Candidate {
    /// 原始提交号。
    pub oid: Oid,
    /// 唯一父节点，不能确认时为空。
    pub parent: Option<Oid>,
    /// 实际多行消息。
    pub message: String,
    /// 包含新旧路径的变更集合。
    pub paths: BTreeSet<PathBuf>,
}

/// 由四级来源解析的业务规则。安全性校验不受预设放宽。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Rules {
    /// 显式要求通过的本地和远端节点。
    pub required: Vec<String>,
    /// 仅使用脱敏环境标识。
    pub environment: String,
    /// 配置所需目标。额外目标由操作者添加。
    pub targets: Vec<String>,
    /// 建议归测试的路径段。
    pub tests: Vec<String>,
    /// 不允许参与自动交付的路径段。
    pub private: Vec<String>,
    /// 测试提交类型。
    pub test_type: String,
    /// 测试正文必需字样。
    pub test_body: String,
    /// 业务标题模板。
    pub business: String,
    /// 最低验收要求。
    pub validation: String,
    /// 允许的清理方式。
    pub cleanup: String,
    /// 是否可由人批准提交。
    pub commit: bool,
    /// 逐层收窄的 Git 能力。
    pub git: Vec<String>,
}

/// 路径规则只匹配单一段的通配符，不解释正则和命令。
fn matches_part(pattern: &str, part: &str) -> bool {
    let mut rest = part;
    let mut parts = pattern.split('*');
    if let Some(prefix) = parts.next() {
        let Some(tail) = rest.strip_prefix(prefix) else {
            return false;
        };
        rest = tail;
    }
    let mut pieces = parts.peekable();
    while let Some(piece) = pieces.next() {
        if pieces.peek().is_none() {
            return rest.ends_with(piece);
        }
        let Some((_, tail)) = rest.split_once(piece) else {
            return false;
        };
        rest = tail;
    }
    rest.is_empty()
}

impl Rules {
    /// 读取已经完成退让和禁用处理的字段，不落回隐藏的业务预设。
    pub fn resolve(policy: &Effective) -> Self {
        let get = |key: &str| {
            policy
                .fields
                .get(key)
                .filter(|v| !v.disabled && v.conflict.is_none())
                .map(|v| v.values.clone())
                .unwrap_or_default()
        };
        let scalar = |key: &str| get(key).into_iter().next().unwrap_or_default();
        Self {
            required: get("delivery.requires"),
            environment: scalar("delivery.environment"),
            targets: get("delivery.targets"),
            tests: get("delivery.tests"),
            private: get("delivery.private"),
            test_type: scalar("delivery.test_type"),
            test_body: scalar("delivery.test_body"),
            business: scalar("delivery.business"),
            validation: scalar("delivery.validation"),
            cleanup: scalar("delivery.cleanup"),
            commit: scalar("delivery.commit") == "human",
            git: get("git.actions"),
        }
    }

    /// 对新增、删除和改名两侧做同一分类。
    pub fn track(&self, path: &Path) -> Option<Track> {
        let matches = |list: &[String]| {
            path.iter()
                .filter_map(|s| s.to_str())
                .any(|p| list.iter().any(|pattern| matches_part(pattern, p)))
        };
        if matches(&self.private) || !crate::history::work_path(path) {
            None
        } else if matches(&self.tests) {
            Some(Track::Tests)
        } else {
            Some(Track::Business)
        }
    }

    /// 人工确认前核对真实路径和完整消息。标题或正文单独命中都不改变归属。
    pub fn classify(&self, paths: &BTreeSet<PathBuf>, message: &str) -> Result<Track, String> {
        let mut lines = message.lines();
        let title = lines.next().unwrap_or_default();
        if paths.is_empty()
            || title.trim().is_empty()
            || message.contains('\0')
            || message.len() > 16384
        {
            return Err("空补丁、空消息或超限，须核实".into());
        }
        if self.test_type.is_empty() || self.test_body.is_empty() {
            return Err("测试分类未启用，请先核对规则".into());
        }
        let test_title = title
            .strip_prefix(&self.test_type)
            .and_then(|s| s.strip_prefix('('))
            .and_then(|s| s.split_once("):"))
            .is_some_and(|(scope, text)| {
                !scope.trim().is_empty()
                    && !scope.contains(')')
                    && text.starts_with(char::is_whitespace)
                    && !text.trim().is_empty()
            });
        let test_body = lines.any(|line| line.contains(&self.test_body));
        if test_title != test_body {
            return Err("测试标题和正文只命中一项，待判".into());
        }
        let track = if test_title {
            Track::Tests
        } else {
            Track::Business
        };
        if paths.iter().any(|p| self.track(p) != Some(track)) {
            return Err("路径与标题不符、混合或含私有材料，须拆分".into());
        }
        Ok(track)
    }

    /// 按审阅过的索引项分轨，改名两侧分类必须一致。
    pub fn split(&self, files: &[Change], track: Track) -> Result<BTreeSet<PathBuf>, String> {
        let mut selected = BTreeSet::new();
        for c in files
            .iter()
            .filter(|c| c.side == crate::history::Side::Index)
        {
            let kind = self.track(&c.path).ok_or("索引含私有路径，须人工分离")?;
            if c.previous
                .as_ref()
                .is_some_and(|p| self.track(p) != Some(kind))
            {
                return Err("跨类别改名请先拆分".into());
            }
            if kind == track {
                selected.insert(c.path.clone());
                selected.extend(c.previous.clone())
            }
        }
        if selected.is_empty() {
            return Err("当前轨道没有待提交项".into());
        }
        Ok(selected)
    }

    /// 模板只用来构造用户可核对的提交消息，无 shell 展开。
    pub fn message(
        &self,
        id: &str,
        track: Track,
        summary: &str,
        body: &str,
    ) -> Result<String, String> {
        if summary.trim().is_empty()
            || summary.contains(['\n', '\r'])
            || summary.chars().any(char::is_control)
        {
            return Err("请填写单行变更摘要".into());
        }
        let subject = match track {
            Track::Tests => format!("{}({id}): {}", self.test_type, summary.trim()),
            Track::Business if !self.business.is_empty() => self
                .business
                .replace("{id}", id)
                .replace("{summary}", summary.trim()),
            _ => return Err("当前轨道没有可用模板".into()),
        };
        Ok(format!("{subject}\n\n{}", body.trim())
            .trim_end()
            .to_owned())
    }
}

impl Ledger {
    /// 只采用本次送验且输入版本相同的真实通过记录。零测试不会沿用较早的测试成功。
    pub fn passed(&self, rules: &Rules) -> bool {
        let Some(attempt) = self.attempt else {
            return false;
        };
        let mut human = false;
        let mut tests = false;
        for e in self
            .evidence
            .iter()
            .filter(|e| e.input == self.input && e.attempt == attempt)
        {
            match e.kind {
                ResultKind::Human => human = true,
                ResultKind::Tests(n) => tests = n > 0,
                ResultKind::Failed => return false,
                _ => (),
            }
        }
        match rules.validation.as_str() {
            "both" => human && tests,
            "tests" => tests,
            "human" => human,
            _ => false,
        }
    }

    /// 被改写的历史不能从旧凭据借用分类。
    pub fn source(&self, oid: &Oid) -> Option<&Source> {
        self.sources.iter().find(|s| s.oid == *oid)
    }
}

/// 每个源在每个目标上只能属于一类，计数可直接相加。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    /// 目标版本和交付证据一致。
    Applied,
    /// 可按顺序选取。
    Pending,
    /// 明确排除并有理由。
    Excluded,
    /// 有缺口、漂移或未知分类。
    Unknown,
    /// 本次优选冲突。
    Conflict,
}
impl Status {
    /// 统一标题与筛选口径。
    pub fn label(self) -> &'static str {
        match self {
            Self::Applied => "已核实",
            Self::Pending => "待合入",
            Self::Excluded => "已排除",
            Self::Unknown => "待判",
            Self::Conflict => "冲突",
        }
    }
}

/// 按已记录的来源和目标 OID 复核。只发现可达、补丁相等或回退时仍须显式核验。
pub fn status(ledger: &Ledger, target: &Target, tip: Option<&Oid>, oid: &Oid) -> Status {
    if target.conflict.as_ref().is_some_and(|c| c.source == *oid) {
        return Status::Conflict;
    }
    let Some(source) = ledger.source(oid) else {
        return Status::Unknown;
    };
    if source.track != Track::Business {
        return if source.reason.trim().is_empty() {
            Status::Unknown
        } else {
            Status::Excluded
        };
    }
    let Some(m) = target.results.iter().find(|m| m.source == *oid) else {
        return Status::Pending;
    };
    if m.reason.trim().is_empty() || tip != Some(&m.checked) {
        return Status::Unknown;
    }
    if m.applied.is_some() {
        Status::Applied
    } else {
        Status::Excluded
    }
}

/// 实际目标检出及内容证据。父子关系、同内容和手动核验不能相互替代。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Destination {
    /// 当前目标提交。缺失时只能按明确基线新建。
    pub tip: Option<Oid>,
    /// 目标正在主检出。
    pub mounted: bool,
    /// 其他目录占用。
    pub occupied: bool,
    /// 同源可达的候选。
    pub contains: BTreeSet<Oid>,
    /// 本次源补丁涉及的文件与目标逐一相等。
    pub exact: BTreeSet<Oid>,
    /// 正在解决的源对象。
    pub picking: Option<Oid>,
    /// 未合并路径及各侧内容。
    pub conflicts: Vec<Triple>,
    /// 目标已暂存和未暂存文件。
    pub changes: Vec<Change>,
    /// 目标独立操作。
    pub operation: Option<String>,
    /// 冲突现场是否有其他不属于本次的内容。
    pub foreign: bool,
}

/// 缺失侧明确保留为空，文本仅展示受限片段。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Triple {
    /// 相对路径。
    pub path: PathBuf,
    /// Base、Ours、Theirs。
    pub sides: [Option<(Oid, String)>; 3],
}

/// 可执行的本地单仓动作。只允许应用层从预览中的已核实对象构造。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    /// 仅选中轨道文件。
    Commit(Track, String, BTreeSet<PathBuf>),
    /// 保持索引，仅软撤回本地提交。
    Undo(Oid),
    /// 明确的发布起点。
    Create(String, Oid),
    /// 优选到主检出。
    Pick(String, Oid),
    /// 仅处理人工选中的冲突路径。
    Resolve(String, Oid, PathBuf, Choice),
    /// 继续已认领的优选。
    Continue(String, Oid),
    /// 放弃已认领的优选。
    Abort(String, Oid),
    /// 移除干净任务树，保留分支。
    Remove,
}

/// 冲突解决方式，整体选边也需显式确认。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Choice {
    /// 采用已编辑的工作文件。
    Edited,
    /// 采用本目标版本。
    Ours,
    /// 采用优选来源版本。
    Theirs,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        discovery::{Evidence as Facts, Override},
        policy::Policy,
    };

    /// 解析真实内置提供方，避免测试自编一套分类规则。
    fn rules() -> Result<Rules, String> {
        let p = Policy::default().resolve("service", &Facts::default(), None, &[])?;
        assert!(
            !p.conflicted(),
            "{:?}",
            p.fields
                .iter()
                .filter(|(_, r)| r.conflict.is_some())
                .collect::<Vec<_>>()
        );
        Ok(Rules::resolve(&p))
    }

    /// 标题与正文四种组合，纯业务、测试与私密材料严格分开。
    #[test]
    fn message_and_scope_both_required() -> Result<(), String> {
        let r = rules()?;
        let tests = [
            PathBuf::from("src/tests/flow.rs"),
            "api.test.ts".into(),
            "pkg/ExampleTest.java".into(),
        ]
        .into();
        let source = [PathBuf::from("src/flow.rs")].into();
        let msg = r.message("sample", Track::Tests, "scope", "包含测试代码")?;
        assert_eq!(r.classify(&tests, &msg)?, Track::Tests);
        assert_eq!(r.classify(&source, "sample change")?, Track::Business);
        assert!(r.classify(&source, &msg).is_err());
        assert!(r.classify(&tests, "test(x): summary").is_err());
        assert!(r.classify(&tests, "regular\n\n测试代码").is_err());
        assert!(r.classify(&tests, "regular").is_err());
        assert!(r.classify(&tests, "test(x):summary\n测试代码").is_err());
        assert!(r.classify(&tests, "test(): scope\n测试代码").is_err());
        assert!(
            r.classify(&tests.union(&source).cloned().collect(), &msg)
                .is_err()
        );
        assert!(
            r.classify(&[PathBuf::from("tests/.env.dev")].into(), &msg)
                .is_err()
        );
        assert!(r.classify(&BTreeSet::new(), &msg).is_err());
        Ok(())
    }

    /// 禁用、恢复继承、字段覆盖和非法目标沿用同一套策略校验。
    #[test]
    fn delivery_policy_respects_scoped_overrides() -> Result<(), String> {
        let mut p = Policy::default();
        p.workspace.insert(
            "delivery.validation".into(),
            Override::Set(vec!["human".into()]),
        );
        p.workspace
            .insert("delivery.commit".into(), Override::Disable);
        let layer = [
            (
                "delivery.targets".into(),
                Override::Set(vec!["release/a".into(), "release/b".into()]),
            ),
            ("delivery.validation".into(), Override::Inherit),
            ("delivery.tests".into(), Override::Set(vec!["spec".into()])),
        ]
        .into();
        let r = Rules::resolve(&p.resolve("service", &Facts::default(), Some(&layer), &[])?);
        assert_eq!(r.targets, ["release/a", "release/b"]);
        assert_eq!(r.validation, "human");
        assert!(!r.commit);
        assert_eq!(r.track(Path::new("spec/a")), Some(Track::Tests));
        let bad = [(
            "delivery.targets".into(),
            Override::Set(vec!["-unsafe".into()]),
        )]
        .into();
        assert!(
            p.resolve("service", &Facts::default(), Some(&bad), &[])?
                .conflicted()
        );
        Ok(())
    }

    /// 无验证、零用例、仅编译、旧版本和旧批次都不能放行。
    #[test]
    fn proof_is_bound_to_attempt_and_content() -> Result<(), String> {
        let r = rules()?;
        let attempt = Uuid::new_v4();
        let mut l = Ledger {
            attempt: Some(attempt),
            input: "digest".into(),
            ..Ledger::default()
        };
        for (kind, ok) in [
            (ResultKind::Skipped, false),
            (ResultKind::Built, false),
            (ResultKind::Tests(0), false),
            (ResultKind::Human, false),
            (ResultKind::Tests(2), true),
            (ResultKind::Tests(0), false),
            (ResultKind::Tests(5), true),
        ] {
            l.evidence.push(Evidence {
                execution: None,
                input: l.input.clone(),
                attempt,
                kind,
                detail: "limited checks".into(),
            });
            assert_eq!(l.passed(&r), ok);
        }
        l.attempt = Some(Uuid::new_v4());
        assert!(!l.passed(&r));
        l.attempt = Some(attempt);
        l.input = "different".into();
        assert!(!l.passed(&r));
        Ok(())
    }

    /// 目标一的两笔成功和一笔排除，不能放行另一条冲突目标。外部回退使原核验过期。
    #[test]
    fn matrix_keeps_targets_independent() -> Result<(), String> {
        let make = |s: &str| Oid::parse(&s.repeat(40)).ok_or("对象");
        let ids = [make("1")?, make("2")?, make("3")?];
        let mut ledger = Ledger::default();
        for (i, oid) in ids.iter().enumerate() {
            ledger.sources.push(Source {
                oid: oid.clone(),
                track: if i == 1 {
                    Track::Tests
                } else {
                    Track::Business
                },
                owned: true,
                reason: "checked".into(),
            });
        }
        let current = make("4")?;
        let changed = make("5")?;
        let mut a = Target::default();
        for i in [0, 2] {
            a.results.push(Mapping {
                source: ids[i].clone(),
                applied: Some(current.clone()),
                checked: current.clone(),
                reason: "verified".into(),
                at: 5,
            })
        }
        let mut b = a.clone();
        b.results.pop();
        b.conflict = Some(Conflict {
            operation: Uuid::new_v4(),
            before: current.clone(),
            source: ids[2].clone(),
            paths: BTreeSet::new(),
        });
        let list = |t: &Target, tip: &Oid| {
            ids.iter()
                .map(|i| status(&ledger, t, Some(tip), i))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            list(&a, &current),
            [Status::Applied, Status::Excluded, Status::Applied]
        );
        assert_eq!(
            list(&b, &current),
            [Status::Applied, Status::Excluded, Status::Conflict]
        );
        assert_eq!(
            list(&a, &changed),
            [Status::Unknown, Status::Excluded, Status::Unknown]
        );
        Ok(())
    }

    /// 分轨改名需将原路径一并核对，跨轨变更不得提交。
    #[test]
    fn renames_never_span_tracks() -> Result<(), String> {
        let r = rules()?;
        let mut c = Change {
            side: crate::history::Side::Index,
            code: 'R',
            path: "src/after".into(),
            previous: Some("src/before".into()),
        };
        assert_eq!(r.split(&[c.clone()], Track::Business)?.len(), 2);
        c.previous = Some("tests/old".into());
        assert!(r.split(&[c], Track::Business).is_err());
        Ok(())
    }
}

#[cfg(test)]
mod validation_rules {
    use super::*;
    use crate::{
        discovery::{Evidence, Override},
        policy::Policy,
    };
    /// 仓级环境和需求必选项各自继承，清空只影响本需求。
    #[test]
    fn validation_rules_follow_layers() -> Result<(), String> {
        let mut p = Policy::default();
        p.workspace.insert(
            "delivery.requires".into(),
            Override::Set(vec!["job.unit".into(), "health.cd".into()]),
        );
        p.repositories.insert(
            "a".into(),
            [(
                "delivery.environment".into(),
                Override::Set(vec!["qa".into()]),
            )]
            .into(),
        );
        let cfg = p.resolve("a", &Evidence::default(), None, &[])?;
        assert!(!cfg.conflicted());
        let rules = Rules::resolve(&cfg);
        assert_eq!(rules.environment, "qa");
        assert_eq!(rules.required, ["job.unit", "health.cd"]);
        let layer = [("delivery.requires".into(), Override::Clear)].into();
        let cleared = Rules::resolve(&p.resolve("a", &Evidence::default(), Some(&layer), &[])?);
        assert_eq!(cleared.environment, "qa");
        assert!(cleared.required.is_empty());
        let bad = [(
            "delivery.requires".into(),
            Override::Set(vec!["unknown.action".into()]),
        )]
        .into();
        assert!(
            p.resolve("a", &Evidence::default(), Some(&bad), &[])?
                .conflicted()
        );
        Ok(())
    }
}
