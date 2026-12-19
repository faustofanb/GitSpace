//! 只读发现的条件装配。字段独立求值，配置不能改变文件读取白名单或授予命令权限。

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// 允许识别的规则来源。原文只按需打开，内容不作为授权。
pub const RULE_FILES: &[&str] = &["AGENTS.md", ".editorconfig", "CLAUDE.md"];
/// 可同时产生发现证据和安装器候选的包管理器。
pub const NODE_MANAGERS: &[&str] = &["pnpm", "npm", "yarn", "bun"];
/// 工具嗅探的读取边界。仅包清单需要读取 packageManager 字段。
pub const MANIFESTS: &[&str] = &[
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "Cargo.toml",
    "go.mod",
    "pubspec.yaml",
    "package.json",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
];

/// 每条声明只产生一个字段的建议值。无脚本、路径扩展或动态加载。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    /// 提供方稳定标识。
    pub id: String,
    /// 能力字段，按键合并。
    pub field: String,
    /// 需要全部命中的文件名或包管理器声明。
    #[serde(default)]
    pub requires: Vec<String>,
    /// 同类实现取最高优先级。
    #[serde(default)]
    pub priority: i32,
    /// 同一字段的值，列表整体替换。
    pub values: Vec<String>,
}

/// 显式差量。继承仅撤销本层，不复活上一层的禁用项。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Override {
    /// 仅使用指定实现。缺条件时保留错误。
    Use(String),
    /// 替换字段值。
    Set(Vec<String>),
    /// 禁用能力，阻止嗅探补回。
    Disable,
    /// 保留能力但清空值。
    Clear,
    /// 忽略本层，等同删除差量。
    Inherit,
}

/// 仅写发生改变的字段。
pub type Layer = BTreeMap<String, Override>;

/// 每个工作区独有的可选发现配置。需求层由调用者在当前区显式传入。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryConfig {
    /// 内置通用预设版本。
    pub schema_version: u32,
    /// 在同一能力上优先于内置实现。
    #[serde(default)]
    pub providers: Vec<Provider>,
    /// 预设补丁。
    #[serde(default)]
    pub preset: Layer,
    /// 工作区补丁。
    #[serde(default)]
    pub workspace: Layer,
    /// 以本区相对路径为键，根仓用点。
    #[serde(default)]
    pub repositories: BTreeMap<String, Layer>,
}

impl Default for DiscoveryConfig {
    /// 零配置即启用通用预设。
    fn default() -> Self {
        Self {
            schema_version: 1,
            providers: vec![],
            preset: Layer::new(),
            workspace: Layer::new(),
            repositories: BTreeMap::new(),
        }
    }
}

/// 最终字段与解释。同级冲突不产生假默认。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Resolution {
    /// 实际选中的实现。清空、直接设值和冲突都不保留旧实现。
    pub provider: Option<String>,
    /// 生效的列表。
    pub values: Vec<String>,
    /// 层级、命中、退让和覆盖链。
    pub trace: Vec<String>,
    /// 冲突、未知实现或条件缺失。
    pub conflict: Option<String>,
    /// 禁用与清空的区别。
    pub disabled: bool,
}

/// 只记录规则来源及文件版本。正文不写入快照或登记表。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RuleSource {
    /// 限定在客户根或当前仓下的相对路径。
    pub path: std::path::PathBuf,
    /// 扫描时文件长度。
    pub bytes: u64,
    /// 用于发现扫描后编辑。
    pub modified: Option<std::time::SystemTime>,
}

/// 仓库根所见事实和逐字段求值结果。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Evidence {
    /// 已核实文件和声明。
    pub features: BTreeSet<String>,
    /// 客户根与仓内规则的相对位置。
    pub rules: Vec<RuleSource>,
    /// 不能核实的文件。
    pub warnings: Vec<String>,
    /// 预览期间解析的工具能力。
    pub fields: BTreeMap<String, Resolution>,
}

impl Evidence {
    /// 统一供列表与详情展示，未知不得暗示已安装。
    pub fn tools(&self) -> String {
        let mut labels: Vec<_> = self
            .fields
            .iter()
            .filter(|(k, _)| k.starts_with("tool."))
            .flat_map(|(_, r)| r.values.clone())
            .collect();
        if self.fields.values().any(|r| r.conflict.is_some()) {
            labels.push("待核对".into());
        }
        if labels.is_empty() {
            "未识别".into()
        } else {
            labels.join(" · ")
        }
    }
}

/// 通用预设以数据描述，具体仓库名、分支或命令不参与匹配。
fn builtin() -> Vec<Provider> {
    let mut providers = vec![Provider {
        id: "standard".into(),
        field: "scan.exclude".into(),
        requires: vec![],
        priority: 0,
        values: [
            "node_modules",
            "target",
            "dist",
            "vendor",
            "build",
            "__pycache__",
        ]
        .map(String::from)
        .to_vec(),
    }];
    for (id, field, file, value) in [
        ("maven", "tool.jvm", "pom.xml", "Maven"),
        ("gradle", "tool.jvm", "build.gradle", "Gradle"),
        ("gradle-kts", "tool.jvm", "build.gradle.kts", "Gradle"),
        ("cargo", "tool.rust", "Cargo.toml", "Cargo"),
        ("go", "tool.go", "go.mod", "Go"),
        ("dart", "tool.dart", "pubspec.yaml", "Dart / Flutter"),
        ("node", "tool.node", "package.json", "Node.js"),
    ] {
        providers.push(Provider {
            id: id.into(),
            field: field.into(),
            requires: vec![file.into()],
            priority: 0,
            values: vec![value.into()],
        });
    }
    for (manager, lock) in [
        ("pnpm", "pnpm-lock.yaml"),
        ("npm", "package-lock.json"),
        ("yarn", "yarn.lock"),
        ("bun", "bun.lock"),
        ("bun", "bun.lockb"),
    ] {
        providers.push(Provider {
            id: lock.into(),
            field: "tool.node".into(),
            requires: vec![lock.into()],
            priority: 10,
            values: vec![manager.into()],
        });
        if lock != "bun.lockb" {
            let feature = format!("packageManager={manager}");
            providers.push(Provider {
                id: feature.clone(),
                field: "tool.node".into(),
                requires: vec![feature],
                priority: 10,
                values: vec![manager.into()],
            });
        }
    }
    providers
}

impl DiscoveryConfig {
    /// 未知 schema、重复 ID 和无效作用域必须明确报错。
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != 1 {
            return Err("不支持此发现配置版本".into());
        }
        let mut ids: BTreeSet<_> = builtin().into_iter().map(|p| p.id).collect();
        for p in &self.providers {
            if p.id.is_empty()
                || !ids.insert(p.id.clone())
                || !p.field.starts_with("tool.")
                || p.values.is_empty()
            {
                return Err(format!("请核对工具实现的 ID、字段和值 · {}", p.id));
            }
        }
        for (layer, allow_scan) in [(&self.preset, true), (&self.workspace, true)]
            .into_iter()
            .chain(self.repositories.values().map(|l| (l, false)))
        {
            if let Some(field) = layer
                .keys()
                .find(|k| !(k.starts_with("tool.") || (allow_scan && *k == "scan.exclude")))
            {
                return Err(format!("未知或越界配置项 · {field}"));
            }
        }
        Ok(())
    }

    /// 客户级扫描排除项在接触仓文件前求值。隐藏目录和软链不受此字段支配。
    pub fn exclusions(&self) -> Resolution {
        self.resolve("scan.exclude", None, None, &BTreeSet::new(), &builtin())
    }

    /// 按仓和可选需求补丁装配工具，未命中的通用能力不占据详情行。
    pub fn tools(
        &self,
        repo: &str,
        requirement: Option<&Layer>,
        facts: &BTreeSet<String>,
    ) -> BTreeMap<String, Resolution> {
        let defaults = builtin();
        let mut keys: BTreeSet<_> = defaults
            .iter()
            .chain(&self.providers)
            .map(|p| p.field.as_str())
            .collect();
        let local = self.repositories.get(repo);
        for layer in [
            Some(&self.preset),
            Some(&self.workspace),
            local,
            requirement,
        ]
        .into_iter()
        .flatten()
        {
            keys.extend(layer.keys().map(String::as_str));
        }
        keys.into_iter()
            .filter(|key| key.starts_with("tool."))
            .filter_map(|key| {
                let result = self.resolve(key, local, requirement, facts, &defaults);
                (!result.trace.is_empty() || result.conflict.is_some())
                    .then(|| (key.to_owned(), result))
            })
            .collect()
    }

    /// 先计算候选证据，再应用显式选择。实现缺失时禁止回退到同名默认。
    fn resolve(
        &self,
        key: &str,
        repo: Option<&Layer>,
        requirement: Option<&Layer>,
        facts: &BTreeSet<String>,
        defaults: &[Provider],
    ) -> Resolution {
        resolve_field(
            key,
            defaults,
            &self.providers,
            facts,
            &[
                ("预设", Some(&self.preset)),
                ("工作区", Some(&self.workspace)),
                ("仓库", repo),
                ("需求", requirement),
            ],
        )
    }
}

/// 发现与策略共享同一优先级、条件、显式选择和退让语义。层按弱到强传入。
pub(crate) fn resolve_field(
    key: &str,
    defaults: &[Provider],
    providers: &[Provider],
    facts: &BTreeSet<String>,
    layers: &[(&str, Option<&Layer>)],
) -> Resolution {
    let mut result = Resolution::default();
    let matches = |p: &&Provider| p.field == key && p.requires.iter().all(|f| facts.contains(f));
    let custom: Vec<_> = providers.iter().filter(matches).collect();
    let standard: Vec<_> = defaults.iter().filter(matches).collect();
    let candidates = if custom.is_empty() {
        &standard
    } else {
        &custom
    };
    let top = candidates.iter().map(|p| p.priority).max();
    let mut selected = None;
    for (source, providers) in [("内置", &standard), ("自定义", &custom)] {
        for p in providers {
            let winner = (source == "自定义" || custom.is_empty()) && Some(p.priority) == top;
            result.trace.push(format!(
                "{source} {} · {} → {}{}",
                p.id,
                p.requires.join(" + "),
                p.values.join("、"),
                if winner { "" } else { " · 已退让" }
            ));
            if winner {
                // 内置声明与锁文件一致时是两份印证，互斥实现并列时不能随机挑一个。
                if selected.is_some() && (!custom.is_empty() || result.values != p.values) {
                    result.conflict =
                        Some(format!("{key} 同优先级冲突，请核对声明与来源或指定实现"));
                }
                selected = Some(&p.id);
                result.values.clone_from(&p.values);
            }
        }
    }
    if result.conflict.is_some() {
        result.values.clear();
    } else {
        result.provider = selected.cloned();
    }
    for &(name, layer) in layers {
        let Some(op) = layer.and_then(|l| l.get(key)) else {
            continue;
        };
        let action = match op {
            Override::Use(id) => format!("指定 {id}"),
            Override::Set(values) => format!("覆盖为 [{}]", values.join("、")),
            Override::Disable => "禁用".into(),
            Override::Clear => "清空".into(),
            Override::Inherit => "恢复继承".into(),
        };
        result.trace.push(format!("{name} · {action}"));
        if *op == Override::Inherit {
            continue;
        }
        result.disabled = *op == Override::Disable;
        result.conflict = None;
        if let Some(old) = result.provider.take()
            && !matches!(op,Override::Use(id) if *id==old)
        {
            result.trace.push(format!("{old} · 因{name}显式设置退让"));
        }
        result.values = match op {
            Override::Set(values) => values.clone(),
            Override::Use(id) => match custom.iter().chain(&standard).find(|p| &p.id == id) {
                Some(p) => {
                    result.provider = Some(p.id.clone());
                    p.values.clone()
                }
                None => {
                    let reason = providers
                        .iter()
                        .chain(defaults)
                        .find(|p| p.field == key && &p.id == id)
                        .map(|p| {
                            p.requires
                                .iter()
                                .filter(|s| !facts.contains(*s))
                                .cloned()
                                .collect::<Vec<_>>()
                                .join("、")
                        })
                        .map(|missing| format!("缺少条件 {missing}"))
                        .unwrap_or_else(|| "未注册，请核对实现 ID".into());
                    result.conflict = Some(format!("{key} · {id} · {reason}"));
                    vec![]
                }
            },
            _ => vec![],
        };
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 同级候选平局不受注册次序影响。指定未知实现时不能退回默认。
    #[test]
    fn ambiguous_custom_providers_require_a_choice() {
        let mut config = DiscoveryConfig::default();
        for id in ["first", "second"] {
            config.providers.push(Provider {
                id: id.into(),
                field: "tool.jvm".into(),
                requires: vec!["pom.xml".into()],
                priority: 10,
                values: vec![id.into()],
            });
        }
        let facts = ["pom.xml".into()].into();
        for _ in 0..2 {
            let tools = config.tools("demo", None, &facts);
            assert!(tools["tool.jvm"].conflict.is_some());
            assert!(tools["tool.jvm"].values.is_empty());
            config.providers.reverse();
        }
        config
            .workspace
            .insert("tool.jvm".into(), Override::Use("second".into()));
        assert_eq!(
            config.tools("demo", None, &facts)["tool.jvm"].values,
            ["second"]
        );
        assert!(
            config.tools("demo", None, &BTreeSet::new())["tool.jvm"]
                .conflict
                .is_some()
        );
        config.providers.push(config.providers[0].clone());
        assert!(config.validate().is_err());
    }

    /// 证据冲突不随机匹配，声明与锁一致时仅显示一个结果。
    #[test]
    fn package_manager_requires_agreement() {
        for (name, conflict) in [("pnpm", false), ("npm", true)] {
            let facts = [
                "package.json".into(),
                "pnpm-lock.yaml".into(),
                format!("packageManager={name}"),
            ]
            .into();
            let tools = DiscoveryConfig::default().tools("web", None, &facts);
            let node = &tools["tool.node"];
            assert_eq!(node.conflict.is_some(), conflict);
            assert_eq!(node.values.is_empty(), conflict);
            assert_eq!(node.trace.len(), 3);
        }
    }

    /// 自定义实现退让、四层差量、清空、禁用、移除恢复及仓隔离均要反向验证。
    #[test]
    fn layered_discovery_preserves_unrelated_fields() {
        let mut config = DiscoveryConfig::default();
        let facts = ["Cargo.toml".into(), "package.json".into()].into();
        let key = "tool.node";
        config.providers.push(Provider {
            id: "local".into(),
            field: key.into(),
            priority: -1,
            requires: vec!["package.json".into()],
            values: vec!["local".into()],
        });
        let tools = config.tools("a", None, &facts);
        assert_eq!(tools[key].values, ["local"]);
        assert!(tools[key].trace[0].contains("退让"));
        config
            .preset
            .insert(key.into(), Override::Set(vec!["preset".into()]));
        config.workspace.insert(key.into(), Override::Disable);
        config
            .repositories
            .insert("a".into(), [(key.into(), Override::Clear)].into());
        let mut req = Layer::from([(key.into(), Override::Use("node".into()))]);
        let result = config.tools("a", Some(&req), &facts);
        assert_eq!(result[key].values, ["Node.js"]);
        assert_eq!(result["tool.rust"].values, ["Cargo"]);
        req.insert(key.into(), Override::Inherit);
        let result = config.tools("a", Some(&req), &facts);
        assert!(result[key].values.is_empty() && !result[key].disabled);
        assert!(config.tools("b", None, &facts)[key].disabled);
        config.workspace.clear();
        assert_eq!(config.tools("b", None, &facts)[key].values, ["preset"]);
        config.preset.clear();
        config.providers.clear();
        assert_eq!(config.tools("b", None, &facts)[key].values, ["Node.js"]);
        req.insert(key.into(), Override::Use("missing".into()));
        assert!(
            config.tools("a", Some(&req), &facts)[key]
                .conflict
                .is_some()
        );
    }
}
