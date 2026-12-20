//! 仓库联动运维命令。按真实清单文件自动装配默认命令，支持 `policy.json`
//! 工作区/单仓级灵活覆写、禁用与新增，并在选定主检出或工作树内受控异步运行与中止。

use super::*;
use crate::preview::settings::SettingsSection;
use gitspace_application::Registry;
use gitspace_domain::{
    discovery::Override,
    jobs::command as valid_command,
    policy::Policy,
};
use gpui_kit::component::{
    input::{Input, InputState},
    resizable::{ResizableState, h_resizable, resizable_panel},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// 单条可配置或自动装配的仓库命令。
#[derive(Clone, Debug)]
pub(in crate::preview) struct RepoCommand {
    /// 策略键（如 `job.compile`、`job.test`、`service.dev`、`terminal.shell`）。
    pub(in crate::preview) key: String,
    /// 显示名（键的短名）。
    pub(in crate::preview) name: String,
    /// 类别标签（构建 / 检查 / 测试 / 打包 / 服务 / 终端）。
    pub(in crate::preview) kind_key: String,
    /// 实际可执行程序与参数列表。
    pub(in crate::preview) args: Vec<String>,
    /// 来源说明（如 `自动装配 · pom.xml`、`工作区配置`、`单仓覆写`）。
    pub(in crate::preview) source: String,
    /// 是否已在当前作用域被显式禁用。
    pub(in crate::preview) disabled: bool,
    /// 是否存在单仓级覆写。
    pub(in crate::preview) repo_override: bool,
    /// 是否存在工作区级覆写。
    pub(in crate::preview) ws_override: bool,
}

impl RepoCommand {
    /// 中文类别标签。
    pub(in crate::preview) fn kind_label(&self) -> &'static str {
        match self.kind_key.as_str() {
            "compile" => "构建",
            "check" => "检查",
            "test" => "测试",
            "package" => "打包",
            "service" => "服务",
            "terminal" => "终端",
            _ => "命令",
        }
    }

    /// 类别徽章色调。
    #[allow(dead_code)]
    pub(in crate::preview) fn kind_tone(&self) -> shell::Tone {
        match self.kind_key.as_str() {
            "compile" | "package" => shell::Tone::Primary,
            "check" => shell::Tone::Neutral,
            "test" => shell::Tone::Success,
            "service" | "terminal" => shell::Tone::Warning,
            _ => shell::Tone::Neutral,
        }
    }

    /// 人工验收保护时仅允许 `compile`。
    fn allowed_under_manual(&self) -> bool {
        self.kind_key == "compile"
    }
}

/// 单个已登记仓库的检出列表及装配好的命令清单。
#[derive(Clone, Debug)]
pub(in crate::preview) struct RepoOpsEntry {
    /// 相对路径（策略覆写键）。
    pub(super) rel: String,
    /// 主检出身份（供「在 Git 中查看」联动）。
    pub(super) checkout: gitspace_domain::CheckoutIdentity,
    /// 可执行目录列表：`[(标签, 绝对路径)]`（主检出 + 全部有效工作树）。
    pub(super) checkouts: Vec<(String, PathBuf)>,
    /// 当前选中的检出索引。
    pub(super) active_co: usize,
    /// 装配后的命令集合（已合并自动装配 + 工作区层 + 单仓层）。
    pub(super) commands: Vec<RepoCommand>,
    /// 探测到的技术特征文件（用于空态提示）。
    pub(super) detected: Vec<String>,
}

/// 最近一次运行结果快照（有界 800 行）。
#[derive(Clone, Debug, Default)]
pub(super) struct RunSnapshot {
    pub(super) repo_rel: String,
    pub(super) key: String,
    pub(super) cwd: PathBuf,
    pub(super) lines: Vec<String>,
    pub(super) exit_code: Option<i32>,
    pub(super) elapsed_ms: Option<u64>,
    pub(super) cancelled: bool,
    pub(super) error: Option<String>,
}

/// 运维「仓库命令」模式的 UI 状态。
pub(super) struct RepoOpsState {
    pub(super) repos: Vec<RepoOpsEntry>,
    pub(super) active_repo: usize,
    pub(super) selected_key: Option<String>,
    pub(super) running: bool,
    pub(super) cancel: Option<Arc<AtomicBool>>,
    pub(super) run: Option<RunSnapshot>,
    pub(super) panes: Entity<ResizableState>,
    pub(super) _sizing: Subscription,
}

impl RepoOpsState {
    /// 根据已登记仓库、工作区 `policy.json` 草稿及各仓清单文件构建命令视图，并可选定位到指定工作树路径。
    pub(super) fn scan(
        db: &LocalRegistry,
        catalog: &gitspace_application::Catalog,
        key: WorkspaceKey,
        preferred_rel: Option<&str>,
        preferred_checkout: Option<&Path>,
    ) -> io::Result<(Vec<RepoOpsEntry>, usize)> {
        let entry = catalog.find(key)?;
        let profile = db.read(entry)?;
        let policy = db
            .read_policy_draft_text(key)
            .ok()
            .and_then(|raw| LocalRegistry::parse_policy(&raw).ok())
            .unwrap_or_default();
        let port = LocalWorkspace::new(db.clone(), catalog.clone());
        let canon_want = preferred_checkout.and_then(|p| p.canonicalize().ok());
        let mut repos = Vec::with_capacity(profile.repositories.len());
        for co in &profile.repositories {
            let rel = co.relative_path.display().to_string();
            let checkouts = port
                .repo_checkouts(co)
                .unwrap_or_else(|_| vec![(rel.clone(), entry.root.path.join(&co.relative_path))]);
            let root = checkouts
                .first()
                .map(|(_, p)| p.clone())
                .unwrap_or_else(|| entry.root.path.join(&co.relative_path));
            let active_co = preferred_checkout
                .and_then(|want| {
                    checkouts.iter().position(|(_, p)| {
                        p == want
                            || canon_want.is_some()
                                && p.canonicalize().ok() == canon_want
                    })
                })
                .unwrap_or(0);
            let (commands, detected) = assemble_repo_commands(&root, &rel, &policy);
            repos.push(RepoOpsEntry {
                rel,
                checkout: co.clone(),
                checkouts,
                active_co,
                commands,
                detected,
            });
        }
        let active_repo = preferred_rel
            .and_then(|want| repos.iter().position(|r| r.rel == want))
            .unwrap_or(0);
        Ok((repos, active_repo))
    }

    /// 供「运行结果」区域获取当前仓库与命令信息。
    fn current_repo(&self) -> Option<&RepoOpsEntry> {
        self.repos.get(self.active_repo)
    }

    fn current_command(&self) -> Option<&RepoCommand> {
        let repo = self.current_repo()?;
        let key = self.selected_key.as_deref()?;
        repo.commands.iter().find(|c| c.key == key)
    }
}

/// 从 `package.json` 极简安全提取 `scripts` 中的脚本名（无额外 serde_json 依赖）。
fn parse_package_scripts(raw: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(idx) = raw.find("\"scripts\"") else {
        return out;
    };
    let tail = &raw[idx + "\"scripts\"".len()..];
    let Some(open) = tail.find('{') else {
        return out;
    };
    let inner = &tail[open + 1..];
    let mut depth = 1usize;
    let mut in_str = false;
    let mut esc = false;
    let mut cur_key = String::new();
    let mut reading_key = false;
    let mut at_key_pos = true;
    for ch in inner.chars() {
        if in_str {
            if esc {
                esc = false;
                if reading_key {
                    cur_key.push(ch);
                }
                continue;
            }
            match ch {
                '\\' => esc = true,
                '"' => {
                    in_str = false;
                    if reading_key && depth == 1 {
                        let name = cur_key.trim();
                        if !name.is_empty() && name.len() <= 48 {
                            out.insert(name.to_owned());
                        }
                        reading_key = false;
                        cur_key.clear();
                    }
                }
                _ => {
                    if reading_key {
                        cur_key.push(ch);
                    }
                }
            }
            continue;
        }
        match ch {
            '"' => {
                in_str = true;
                if depth == 1 && at_key_pos {
                    reading_key = true;
                    cur_key.clear();
                }
            }
            '{' => {
                depth += 1;
                at_key_pos = false;
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            ':' if depth == 1 => at_key_pos = false,
            ',' if depth == 1 => at_key_pos = true,
            _ => {}
        }
    }
    out
}

/// 读取仓库根清单并叠加 `policy.json` 的工作区/单仓覆写，自动装配默认命令。
pub(in crate::preview) fn assemble_repo_commands(
    root: &Path,
    rel: &str,
    policy: &Policy,
) -> (Vec<RepoCommand>, Vec<String>) {
    let mut map: BTreeMap<String, RepoCommand> = BTreeMap::new();
    let mut detected = Vec::new();
    let mut insert_auto = |key: &str, kind_key: &str, args: &[&str], origin: &str| {
        let name = key
            .split_once('.')
            .map_or(key, |(_, tail)| tail)
            .to_owned();
        map.insert(
            key.to_owned(),
            RepoCommand {
                key: key.to_owned(),
                name,
                kind_key: kind_key.to_owned(),
                args: args.iter().map(|s| (*s).to_owned()).collect(),
                source: format!("自动装配 · {origin}"),
                disabled: false,
                repo_override: false,
                ws_override: false,
            },
        );
    };

    if root.join("pom.xml").is_file() {
        detected.push("pom.xml".into());
        insert_auto("job.compile", "compile", &["mvn", "-DskipTests", "compile"], "pom.xml");
        insert_auto("job.test", "test", &["mvn", "test"], "pom.xml");
        insert_auto("job.package", "package", &["mvn", "-DskipTests", "package"], "pom.xml");
    }
    let pkg_path = root.join("package.json");
    if pkg_path.is_file() {
        detected.push("package.json".into());
        let pm = if root.join("pnpm-lock.yaml").is_file() {
            "pnpm"
        } else if root.join("yarn.lock").is_file() {
            "yarn"
        } else if root.join("bun.lock").is_file() || root.join("bun.lockb").is_file() {
            "bun"
        } else {
            "npm"
        };
        let scripts = std::fs::read_to_string(&pkg_path)
            .map(|s| parse_package_scripts(&s))
            .unwrap_or_default();
        for s in ["dev", "serve", "start"] {
            if scripts.contains(s) {
                insert_auto("service.dev", "service", &[pm, "run", s], "package.json");
                break;
            }
        }
        if scripts.contains("build") {
            insert_auto("job.build", "compile", &[pm, "run", "build"], "package.json");
        }
        for s in ["lint", "typecheck", "check"] {
            if scripts.contains(s) {
                insert_auto("job.lint", "check", &[pm, "run", s], "package.json");
                break;
            }
        }
        if scripts.contains("test") {
            insert_auto("job.test", "test", &[pm, "run", "test"], "package.json");
        }
    }
    if root.join("Cargo.toml").is_file() {
        detected.push("Cargo.toml".into());
        insert_auto("job.check", "check", &["cargo", "check"], "Cargo.toml");
        insert_auto("job.test", "test", &["cargo", "test"], "Cargo.toml");
    }
    if root.join("go.mod").is_file() {
        detected.push("go.mod".into());
        insert_auto("job.build", "compile", &["go", "build", "./..."], "go.mod");
        insert_auto("job.test", "test", &["go", "test", "./..."], "go.mod");
    }
    if root.join("build.gradle").is_file() || root.join("build.gradle.kts").is_file() {
        detected.push("gradle".into());
        insert_auto("job.compile", "compile", &["gradle", "compileJava"], "gradle");
        insert_auto("job.test", "test", &["gradle", "test"], "gradle");
    }

    let apply_layer = |map: &mut BTreeMap<String, RepoCommand>,
                       layer: &gitspace_domain::discovery::Layer,
                       is_repo: bool| {
        for (k, v) in layer {
            if !(k.starts_with("job.") || k.starts_with("service.") || k.starts_with("terminal.")) {
                continue;
            }
            let src_label = if is_repo { "单仓覆写" } else { "工作区配置" };
            let name = k.split_once('.').map_or(k.as_str(), |(_, t)| t).to_owned();
            match v {
                Override::Disable => {
                    let entry = map.entry(k.clone()).or_insert_with(|| RepoCommand {
                        key: k.clone(),
                        name,
                        kind_key: if k.starts_with("service.") {
                            "service".into()
                        } else if k.starts_with("terminal.") {
                            "terminal".into()
                        } else {
                            "check".into()
                        },
                        args: vec![],
                        source: src_label.into(),
                        disabled: true,
                        repo_override: false,
                        ws_override: false,
                    });
                    entry.disabled = true;
                    entry.source = format!("{src_label}（已禁用）");
                    if is_repo {
                        entry.repo_override = true;
                    } else {
                        entry.ws_override = true;
                    }
                }
                Override::Clear => {
                    if let Some(entry) = map.get_mut(k) {
                        entry.args.clear();
                        entry.disabled = true;
                        entry.source = format!("{src_label}（已清空）");
                        if is_repo {
                            entry.repo_override = true;
                        } else {
                            entry.ws_override = true;
                        }
                    }
                }
                Override::Set(list) if !list.is_empty() => {
                    let (kind_key, args) = if k.starts_with("job.") && list.len() >= 2 {
                        let parsed = match list[0].as_str() {
                            "compile" | "check" | "test" | "package" => Some(list[0].clone()),
                            _ => None,
                        };
                        if let Some(kind) = parsed {
                            (kind, list[1..].to_vec())
                        } else {
                            ("check".into(), list.clone())
                        }
                    } else if k.starts_with("service.") {
                        ("service".into(), list.clone())
                    } else if k.starts_with("terminal.") {
                        ("terminal".into(), list.clone())
                    } else {
                        ("check".into(), list.clone())
                    };
                    let entry = RepoCommand {
                        key: k.clone(),
                        name,
                        kind_key,
                        args,
                        source: src_label.into(),
                        disabled: false,
                        repo_override: is_repo,
                        ws_override: !is_repo
                            || map.get(k).is_some_and(|old| old.ws_override),
                    };
                    map.insert(k.clone(), entry);
                }
                _ => {}
            }
        }
    };

    apply_layer(&mut map, &policy.workspace, false);
    if let Some(repo_layer) = policy.repositories.get(rel) {
        apply_layer(&mut map, repo_layer, true);
    }

    let mut commands: Vec<RepoCommand> = map.into_values().collect();
    commands.sort_by(|a, b| {
        let rank = |k: &str| match k {
            "compile" => 0,
            "service" => 1,
            "check" => 2,
            "test" => 3,
            "package" => 4,
            "terminal" => 5,
            _ => 6,
        };
        rank(&a.kind_key)
            .cmp(&rank(&b.kind_key))
            .then_with(|| a.name.cmp(&b.name))
    });
    (commands, detected)
}

impl WorkspacePreview {
    /// 打开「新增/编辑仓库运维命令」配置弹窗并双向写入本区 `policy.json` 草稿。
    fn open_repo_cmd_dialog(
        &mut self,
        repo_rel: String,
        existing: Option<RepoCommand>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_edit = existing.is_some();
        let initial_id = existing.as_ref().map_or("", |c| c.name.as_str()).to_owned();
        let initial_args = existing
            .as_ref()
            .map(|c| c.args.join(" "))
            .unwrap_or_default();
        let initial_kind = existing
            .as_ref()
            .map_or("compile", |c| c.kind_key.as_str())
            .to_owned();
        let initial_scope_repo = existing
            .as_ref()
            .map_or(true, |c| !c.ws_override || c.repo_override);

        let id_input = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("标识，如 build / dev / test")
                .default_value(initial_id)
        });
        let args_input = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("命令与参数，如 mvn -DskipTests compile")
                .default_value(initial_args)
        });
        let kind_state = cx.new(|_| initial_kind);
        let scope_state = cx.new(|_| initial_scope_repo);
        let owner = cx.weak_entity();
        w.open_dialog(cx, move |dialog, _, cx| {
            let cur_kind = kind_state.read(cx).clone();
            let cur_repo_scope = *scope_state.read(cx);
            let mut scope_seg = shell::segmented_wrap(cx);
            for (is_r, id, label) in [
                (true, "rcd-scope-repo", "仅当前仓"),
                (false, "rcd-scope-ws", "工作区默认"),
            ] {
                let st = scope_state.clone();
                scope_seg = scope_seg.child(
                    shell::segmented_item(id, cur_repo_scope == is_r, cx)
                        .child(label)
                        .on_click(move |_, _, cx| {
                            st.update(cx, |v, cx| {
                                *v = is_r;
                                cx.notify();
                            });
                        }),
                );
            }
            let mut kind_seg = shell::segmented_wrap(cx);
            for (k, label) in [
                ("compile", "构建"),
                ("check", "检查"),
                ("test", "测试"),
                ("package", "打包"),
                ("service", "服务"),
            ] {
                let st = kind_state.clone();
                let k_own = k.to_owned();
                kind_seg = kind_seg.child(
                    shell::segmented_item(
                        SharedString::from(format!("rcd-kind-{k}")),
                        cur_kind == k,
                        cx,
                    )
                    .child(label)
                    .on_click(move |_, _, cx| {
                        st.update(cx, |v, cx| {
                            *v = k_own.clone();
                            cx.notify();
                        });
                    }),
                );
            }
            let id_save = id_input.clone();
            let args_save = args_input.clone();
            let kind_save = kind_state.clone();
            let scope_save = scope_state.clone();
            let o_save = owner.clone();
            let repo_save = repo_rel.clone();
            dialog
                .w(px(540.))
                .title(if is_edit {
                    format!("编辑命令 · {repo_rel}")
                } else {
                    format!("新增命令 · {repo_rel}")
                })
                .child(
                    v_flex()
                        .gap_3()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .w(px(64.))
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("作用域"),
                                )
                                .child(scope_seg),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .w(px(64.))
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("类别"),
                                )
                                .child(kind_seg),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("命令标识"),
                                )
                                .child(Input::new(&id_input).small()),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("可执行程序与参数（空格分隔，不支持 shell 包装）"),
                                )
                                .child(Input::new(&args_input).small()),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("rcd-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("rcd-save")
                                .small()
                                .primary()
                                .label("保存并刷新")
                                .on_click(move |_, w, cx| {
                                    let name = id_save.read(cx).value().trim().to_owned();
                                    let args: Vec<String> = args_save
                                        .read(cx)
                                        .value()
                                        .split_whitespace()
                                        .map(str::to_owned)
                                        .collect();
                                    let kind = kind_save.read(cx).clone();
                                    let is_repo_scope = *scope_save.read(cx);
                                    if name.is_empty()
                                        || name.contains('.')
                                        || name.contains("::")
                                        || args.is_empty()
                                        || !valid_command(&args)
                                    {
                                        let _ = o_save.update(cx, |v, cx| {
                                            v.error = Some(
                                                "标识不能为空（不含 . 或 ::），且首项须为受允许的可执行程序名。".into(),
                                            );
                                            cx.notify();
                                        });
                                        return;
                                    }
                                    let policy_key = if kind == "service" {
                                        format!("service.{name}")
                                    } else {
                                        format!("job.{name}")
                                    };
                                    let values = if kind == "service" {
                                        args
                                    } else {
                                        let mut v = vec![kind];
                                        v.extend(args);
                                        v
                                    };
                                    let repo = repo_save.clone();
                                    w.close_dialog(cx);
                                    let _ = o_save.update(cx, |v, cx| {
                                        v.update_repo_policy(
                                            repo,
                                            is_repo_scope,
                                            policy_key,
                                            Some(Override::Set(values)),
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
        });
    }

    /// 异步写入单条命令覆写或恢复到本区 `policy.json` 草稿并即时重新装配命令清单。
    fn update_repo_policy(
        &mut self,
        repo_rel: String,
        repo_scope: bool,
        policy_key: String,
        value: Option<Override>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ws_key) = self.workspace_key() else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        let catalog = self.session.catalog.clone();
        let task = cx.background_spawn(async move {
            let raw = db.read_policy_draft_text(ws_key)?;
            let mut pol = LocalRegistry::parse_policy(&raw)?;
            let layer = if repo_scope {
                pol.repositories.entry(repo_rel.clone()).or_default()
            } else {
                &mut pol.workspace
            };
            match value {
                Some(ov) => {
                    layer.insert(policy_key.clone(), ov);
                }
                None => {
                    layer.remove(&policy_key);
                }
            }
            pol.repositories.retain(|_, l| !l.is_empty());
            let formatted = LocalRegistry::format_policy(&pol);
            db.save_policy_draft_text(ws_key, &formatted)?;
            RepoOpsState::scan(&db, &catalog, ws_key, Some(&repo_rel), None)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    match res {
                        Ok((repos, active_repo)) => {
                            if let Some(ops) = &mut v.ops {
                                ops.repo_ops.repos = repos;
                                ops.repo_ops.active_repo = active_repo;
                            }
                            v.receipt = Some("已更新命令配置并重新装配".into());
                        }
                        Err(e) => {
                            v.error = Some(format!("保存命令配置失败 · {e}"));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 运行仓库联动命令前的核对确认框。
    fn confirm_repo_command(
        &self,
        repo_rel: String,
        cwd: PathBuf,
        cmd: RepoCommand,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cmd_text = cmd.args.join(" ");
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let o_run = owner.clone();
            let repo = repo_rel.clone();
            let dir = cwd.clone();
            let c = cmd.clone();
            let fields = [
                ("目标仓库", repo_rel.clone()),
                ("工作目录", cwd.display().to_string()),
                ("命令与参数", cmd_text.clone()),
                ("配置来源", cmd.source.clone()),
            ];
            let mut card = v_flex()
                .w_full()
                .rounded(px(7.))
                .border_1()
                .border_color(cx.theme().border)
                .overflow_hidden();
            for (i, (k, v)) in fields.iter().enumerate() {
                card = card.child(
                    h_flex()
                        .px_3()
                        .py_1p5()
                        .gap_3()
                        .items_start()
                        .when(i > 0, |r| {
                            r.border_t_1().border_color(cx.theme().border.opacity(0.6))
                        })
                        .child(
                            div()
                                .w(px(76.))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(*k),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .whitespace_normal()
                                .child(v.clone()),
                        ),
                );
            }
            dialog
                .width(px(600.))
                .title(format!("运行命令 · {} / {}", repo_rel, cmd.name))
                .description("将在本机选定检出目录内执行以下程序，可随时点击「中止」终止。")
                .child(card)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("rc-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("rc-go")
                                .small()
                                .primary()
                                .label("确认运行")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let r = repo.clone();
                                    let d = dir.clone();
                                    let cc = c.clone();
                                    let _ = o_run.update(cx, |v, cx| {
                                        v.spawn_repo_command(r, d, cc, w, cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 后台受控执行仓库命令，支持取消令牌轮询回收与有界 800 行输出收集。
    fn spawn_repo_command(
        &mut self,
        repo_rel: String,
        cwd: PathBuf,
        cmd: RepoCommand,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ops) = &mut self.ops else { return };
        if ops.repo_ops.running {
            return;
        }
        let Some((prog, rest)) = cmd.args.split_first() else {
            return;
        };
        let prog = prog.clone();
        let rest = rest.to_vec();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let cmd_text = cmd.args.join(" ");
        ops.repo_ops.running = true;
        ops.repo_ops.cancel = Some(cancel);
        ops.repo_ops.selected_key = Some(cmd.key.clone());
        ops.repo_ops.run = Some(RunSnapshot {
            repo_rel: repo_rel.clone(),
            key: cmd.key.clone(),
            cwd: cwd.clone(),
            lines: vec![format!("$ {cmd_text}"), format!("# 工作目录：{}", cwd.display())],
            exit_code: None,
            elapsed_ms: None,
            cancelled: false,
            error: None,
        });
        cx.notify();

        let task = cx.background_spawn(async move {
            let started = Instant::now();
            let mut child = Command::new(&prog)
                .args(&rest)
                .current_dir(&cwd)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            let stdout = child.stdout.take();
            let stderr = child.stderr.take();
            let t_out = std::thread::spawn(move || {
                let mut buf = Vec::new();
                if let Some(s) = stdout {
                    for line in BufReader::new(s).lines().map_while(Result::ok) {
                        buf.push(line);
                        if buf.len() > 800 {
                            buf.remove(0);
                        }
                    }
                }
                buf
            });
            let t_err = std::thread::spawn(move || {
                let mut buf = Vec::new();
                if let Some(s) = stderr {
                    for line in BufReader::new(s).lines().map_while(Result::ok) {
                        buf.push(line);
                        if buf.len() > 400 {
                            buf.remove(0);
                        }
                    }
                }
                buf
            });
            let mut cancelled = false;
            let status = loop {
                if cancel_bg.load(Ordering::Relaxed) {
                    cancelled = true;
                    let _ = child.kill();
                    break child.wait();
                }
                match child.try_wait() {
                    Ok(Some(st)) => break Ok(st),
                    Ok(None) => std::thread::sleep(Duration::from_millis(60)),
                    Err(e) => break Err(e),
                }
            };
            let mut lines = t_out.join().unwrap_or_default();
            let err_lines = t_err.join().unwrap_or_default();
            if !err_lines.is_empty() {
                if !lines.is_empty() {
                    lines.push("--- stderr ---".into());
                }
                lines.extend(err_lines);
            }
            if lines.len() > 800 {
                let drop_n = lines.len() - 800;
                lines.drain(..drop_n);
            }
            let elapsed_ms = started.elapsed().as_millis() as u64;
            let exit_code = status.ok().and_then(|s| s.code());
            Ok::<_, io::Error>((lines, exit_code, elapsed_ms, cancelled))
        });

        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if let Some(ops) = &mut v.ops {
                        ops.repo_ops.running = false;
                        ops.repo_ops.cancel = None;
                        if let Some(run) = &mut ops.repo_ops.run {
                            match res {
                                Ok((lines, exit_code, elapsed_ms, cancelled)) => {
                                    run.lines.extend(lines);
                                    if cancelled {
                                        run.lines.push("（已手动中止）".into());
                                    } else if run.lines.len() == 2 {
                                        run.lines.push(format!(
                                            "（执行完成，无输出，退出码 {}）",
                                            exit_code.unwrap_or(-1)
                                        ));
                                    }
                                    run.exit_code = exit_code;
                                    run.elapsed_ms = Some(elapsed_ms);
                                    run.cancelled = cancelled;
                                }
                                Err(e) => {
                                    run.error = Some(e.to_string());
                                    run.lines.push(format!("启动失败 · {e}"));
                                }
                            }
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 渲染运维视图「仓库命令」三栏工作台（左：已登记仓，中：工作树+命令清单，右：详情与输出）。
    pub(super) fn repo_ops_body(
        &self,
        ops: &Ops,
        top_bar: Div,
        cx: &Context<Self>,
    ) -> AnyElement {
        let state = &ops.repo_ops;
        let busy = self.busy();
        let running = state.running;

        // 左栏：已登记仓库列表
        let mut repo_list = v_flex()
            .id("ops-repo-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_1p5()
            .gap(px(2.));
        for (i, r) in state.repos.iter().enumerate() {
            let active = i == state.active_repo;
            let count = r.commands.iter().filter(|c| !c.disabled).count();
            let co_open = r.checkout.clone();
            repo_list = repo_list.child(
                shell::row(("ops-repo", i), active, false, cx)
                    .h(px(34.))
                    .px_2()
                    .gap_1p5()
                    .child(
                        shell::icon("folder-git-2")
                            .size(px(14.))
                            .flex_shrink_0()
                            .text_color(if active {
                                cx.theme().primary
                            } else {
                                cx.theme().muted_foreground
                            }),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_xs()
                                    .when(active, |e| e.font_weight(FontWeight::SEMIBOLD))
                                    .truncate()
                                    .child(match self.workspace_root_path() {
                                        Some(root) => crate::preview::format_repo_key_display(root, &r.rel),
                                        None => r.rel.clone(),
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child(format!("{} 个检出", r.checkouts.len())),
                            ),
                    )
                    .child(shell::count_badge(count, cx))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(ops) = &mut v.ops {
                            ops.repo_ops.active_repo = i;
                            ops.repo_ops.selected_key = ops
                                .repo_ops
                                .repos
                                .get(i)
                                .and_then(|r| r.commands.first().map(|c| c.key.clone()));
                            cx.notify();
                        }
                        let _ = &co_open;
                    })),
            );
        }
        let left_pane = shell::pane(cx)
            .bg(cx.theme().sidebar.opacity(0.6))
            .child(shell::section_header(
                "已登记仓库",
                Some(state.repos.len()),
                cx,
            ))
            .child(repo_list);

        // 中栏：当前仓库检出切换 + 命令列表
        let mut center_pane = shell::pane(cx);
        if let Some(repo) = state.current_repo() {
            let repo_rel = repo.rel.clone();
            let repo_rel_set = repo_rel.clone();
            let repo_rel_add = repo_rel.clone();
            let git_co = repo.checkout.clone();
            let active_co_path = repo
                .checkouts
                .get(repo.active_co)
                .map(|(_, p)| p.clone())
                .unwrap_or_default();

            let mut co_bar = h_flex()
                .id("ops-co-bar")
                .flex_shrink_0()
                .px_3()
                .py_2()
                .gap_1p5()
                .items_center()
                .overflow_x_scroll()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.6))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().muted_foreground)
                        .child("目标目录"),
                );
            for (ci, (label, _)) in repo.checkouts.iter().enumerate() {
                let active = ci == repo.active_co;
                co_bar = co_bar.child(
                    shell::segmented_item(
                        SharedString::from(format!("ops-co-{ci}")),
                        active,
                        cx,
                    )
                    .child(label.clone())
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(ops) = &mut v.ops
                            && let Some(r) = ops.repo_ops.repos.get_mut(ops.repo_ops.active_repo)
                        {
                            r.active_co = ci;
                            cx.notify();
                        }
                    })),
                );
            }

            let active_co_label = repo
                .checkouts
                .get(repo.active_co)
                .map(|(l, _)| l.as_str())
                .unwrap_or_default();
            let linked_req = super::super::work::extract_req_from_worktree(
                active_co_label
                    .split(" · ")
                    .nth(1)
                    .unwrap_or(active_co_label),
                &active_co_path,
            );
            let is_linked_wt = repo.active_co > 0;
            let wt_path_for_git = active_co_path.clone();
            let primary_co_for_git = git_co.clone();
            let sub_bar = h_flex()
                .flex_shrink_0()
                .px_3()
                .h(px(36.))
                .gap_1p5()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.6))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(repo_rel.clone()),
                )
                .when_some(linked_req, |bar, (req_id, _)| {
                    let r_jump = repo_rel.clone();
                    bar.child(
                        Button::new("ops-linked-req")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("link").size(px(12.)))
                            .label(format!("需求 {req_id}"))
                            .tooltip("跳转到该工作树对应的需求详情")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.jump_to_work(
                                    WorkJump {
                                        req_id: Some(req_id.clone()),
                                        repo: Some(r_jump.clone()),
                                        kind: WorkJumpKind::View,
                                    },
                                    w,
                                    cx,
                                );
                            })),
                    )
                })
                .child(self.open_menu_button(
                    "ops-repo-open-ext",
                    active_co_path.clone(),
                    repo_rel.clone(),
                    None,
                    true,
                    cx,
                ))
                .child(
                    Button::new("ops-open-git")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("git-branch").size(px(12.)))
                        .label(if is_linked_wt {
                            "Git 工作树"
                        } else {
                            "在 Git 中查看"
                        })
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if is_linked_wt {
                                let Ok(db) = v.workspace_db() else { return };
                                let catalog = v.session.catalog.clone();
                                let primary = primary_co_for_git.clone();
                                let fallback = primary_co_for_git.clone();
                                let wt = wt_path_for_git.clone();
                                let task = cx.background_spawn(async move {
                                    let port = LocalWorkspace::new(db, catalog);
                                    port.resolve_worktree(&primary, &wt)
                                });
                                cx.spawn_in(w, async move |owner, cx| {
                                    let res = task.await;
                                    let _ = cx.update(|w, cx| {
                                        let _ = owner.update(cx, |v, cx| match res {
                                            Ok(co) => v.open_git(
                                                crate::preview::git::Query::new(co),
                                                w,
                                                cx,
                                            ),
                                            Err(_) => v.open_git(
                                                crate::preview::git::Query::new(fallback),
                                                w,
                                                cx,
                                            ),
                                        });
                                    });
                                })
                                .detach();
                            } else {
                                v.open_git(
                                    crate::preview::git::Query::new(git_co.clone()),
                                    w,
                                    cx,
                                );
                            }
                        })),
                )
                .child(
                    Button::new("ops-goto-cicd")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("rocket").size(px(12.)))
                        .label("去 CI/CD")
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.open_ops_with_mode(Mode::Pipelines, w, cx);
                        })),
                )
                .child(
                    Button::new("ops-repo-settings")
                        .xsmall()
                        .outline()
                        .icon(shell::icon("settings").size(px(12.)))
                        .label("策略配置")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.open_settings_section_scoped(
                                SettingsSection::Automation,
                                Some(repo_rel_set.clone()),
                                w,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("ops-add-cmd")
                        .xsmall()
                        .primary()
                        .icon(shell::icon("plus").size(px(12.)))
                        .label("新增命令")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.open_repo_cmd_dialog(repo_rel_add.clone(), None, w, cx);
                        })),
                );

            let mut cmd_list = v_flex()
                .id("ops-cmd-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_2()
                .gap_1p5();
            if repo.commands.is_empty() {
                let extra = (!repo.detected.is_empty())
                    .then(|| format!("已识别：{}", repo.detected.join("、")));
                cmd_list = cmd_list.child(
                    v_flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .child(shell::empty(
                            "terminal",
                            "暂无可用命令",
                            "点击右上角「新增命令」自定义，或前往「策略配置」导入模板。",
                            cx,
                        ))
                        .when_some(extra, |col, txt| {
                            col.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(txt),
                            )
                        }),
                );
            } else {
                for (ci, cmd) in repo.commands.iter().enumerate() {
                    let selected = state.selected_key.as_deref() == Some(cmd.key.as_str());
                    let manual_blocked = ops.manual && !cmd.allowed_under_manual();
                    let can_run = !busy && !running && !cmd.disabled && !manual_blocked && !cmd.args.is_empty();
                    let sel_key = cmd.key.clone();
                    let c_run = cmd.clone();
                    let r_run = repo_rel.clone();
                    let d_run = active_co_path.clone();
                    let c_edit = cmd.clone();
                    let r_edit = repo_rel.clone();
                    let k_toggle = cmd.key.clone();
                    let r_toggle = repo_rel.clone();
                    let is_disabled = cmd.disabled;
                    let has_override = cmd.repo_override;

                    cmd_list = cmd_list.child(
                        h_flex()
                            .id(SharedString::from(format!("ops-rcmd-{ci}")))
                            .w_full()
                            .px_3()
                            .py_2()
                            .gap_2p5()
                            .items_center()
                            .rounded(px(7.))
                            .border_1()
                            .border_color(if selected {
                                cx.theme().primary.opacity(0.45)
                            } else {
                                cx.theme().border
                            })
                            .bg(if selected {
                                cx.theme().list_active
                            } else {
                                cx.theme().background
                            })
                            .when(!selected, |e| {
                                e.hover(|s| s.bg(cx.theme().list_hover))
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(ops) = &mut v.ops {
                                    ops.repo_ops.selected_key = Some(sel_key.clone());
                                    cx.notify();
                                }
                            }))
                            .child(shell::badge(cmd.kind_label(), cmd.kind_tone(), cx))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .when(is_disabled, |d| {
                                                        d.text_color(cx.theme().muted_foreground)
                                                    })
                                                    .child(cmd.name.clone()),
                                            )
                                            .child(shell::badge(
                                                cmd.source.clone(),
                                                if cmd.disabled {
                                                    shell::Tone::Danger
                                                } else if cmd.repo_override {
                                                    shell::Tone::Success
                                                } else {
                                                    shell::Tone::Neutral
                                                },
                                                cx,
                                            )),
                                    )
                                    .child(
                                        div()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .truncate()
                                            .child(if cmd.args.is_empty() {
                                                "（已清空或禁用）".into()
                                            } else {
                                                cmd.args.join(" ")
                                            }),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .gap_1()
                                    .child(
                                        Button::new(SharedString::from(format!("ops-edit-{ci}")))
                                            .xsmall()
                                            .ghost()
                                            .label("编辑")
                                            .on_click(cx.listener(move |v, _, w, cx| {
                                                cx.stop_propagation();
                                                v.open_repo_cmd_dialog(
                                                    r_edit.clone(),
                                                    Some(c_edit.clone()),
                                                    w,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!("ops-dis-{ci}")))
                                            .xsmall()
                                            .ghost()
                                            .label(if is_disabled || has_override {
                                                "恢复"
                                            } else {
                                                "禁用"
                                            })
                                            .on_click(cx.listener(move |v, _, w, cx| {
                                                cx.stop_propagation();
                                                let val = if is_disabled || has_override {
                                                    None
                                                } else {
                                                    Some(Override::Disable)
                                                };
                                                v.update_repo_policy(
                                                    r_toggle.clone(),
                                                    true,
                                                    k_toggle.clone(),
                                                    val,
                                                    w,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!("ops-run-{ci}")))
                                            .xsmall()
                                            .primary()
                                            .icon(shell::icon("play").size(px(12.)))
                                            .label(if running && selected { "运行中" } else { "运行" })
                                            .disabled(!can_run)
                                            .tooltip(if manual_blocked {
                                                "人工验收保护中，仅允许运行构建（compile）"
                                            } else if cmd.disabled {
                                                "该命令已被禁用"
                                            } else {
                                                "在选定目录内核对并运行"
                                            })
                                            .on_click(cx.listener(move |v, _, w, cx| {
                                                cx.stop_propagation();
                                                v.confirm_repo_command(
                                                    r_run.clone(),
                                                    d_run.clone(),
                                                    c_run.clone(),
                                                    w,
                                                    cx,
                                                );
                                            })),
                                    ),
                            ),
                    );
                }
            }
            center_pane = center_pane.child(sub_bar).child(co_bar).child(cmd_list);
        } else {
            center_pane = center_pane.child(shell::empty(
                "folder-git-2",
                "当前工作区无已登记仓库",
                "请先登记仓库后再运行或配置运维命令。",
                cx,
            ));
        }

        // 右栏：命令详情与实时输出日志
        let mut right_pane = shell::pane(cx);
        let run_snap = state.run.as_ref();
        let active_cmd = state.current_command();
        let header_title = run_snap
            .map(|r| format!("{} · {}", r.repo_rel, r.key))
            .or_else(|| active_cmd.map(|c| c.name.clone()))
            .unwrap_or_else(|| "执行输出".into());
        let mut r_bar = shell::toolbar(cx)
            .px_3()
            .gap_1p5()
            .child(shell::title(header_title));
        if running {
            let cancel_flag = state.cancel.clone();
            r_bar = r_bar.child(Spinner::new().xsmall()).child(
                Button::new("ops-rcmd-stop")
                    .xsmall()
                    .outline()
                    .label("中止")
                    .on_click(move |_, _, _| {
                        if let Some(flag) = &cancel_flag {
                            flag.store(true, Ordering::Relaxed);
                        }
                    }),
            );
        }
        if let Some(snap) = run_snap {
            let copy_text = snap.lines.join("\n");
            let ext_cwd = snap.cwd.clone();
            r_bar = r_bar
                .child(
                    Button::new("ops-rcmd-copy")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("copy").size(px(12.)))
                        .tooltip("复制完整输出")
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                        }),
                )
                .child(
                    Button::new("ops-rcmd-term")
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("square-terminal").size(px(12.)))
                        .tooltip("在当前仓库默认终端打开此目录")
                        .on_click(cx.listener(move |v, _, _, cx| {
                            let rel = v.repo_rel_for_dir(&ext_cwd);
                            v.open_path_in_external(
                                ext_cwd.clone(),
                                &rel,
                                None,
                                None,
                                true,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("ops-rcmd-clear")
                        .xsmall()
                        .ghost()
                        .label("清空")
                        .on_click(cx.listener(|v, _, _, cx| {
                            if let Some(ops) = &mut v.ops {
                                ops.repo_ops.run = None;
                                cx.notify();
                            }
                        })),
                );
        }
        right_pane = right_pane.child(r_bar);
        if let Some(snap) = run_snap {
            let status_badge = if running {
                shell::badge("运行中", shell::Tone::Primary, cx)
            } else if snap.cancelled {
                shell::badge("已中止", shell::Tone::Warning, cx)
            } else if snap.error.is_some() || snap.exit_code.is_some_and(|c| c != 0) {
                shell::badge(
                    format!("退出 {}", snap.exit_code.unwrap_or(-1)),
                    shell::Tone::Danger,
                    cx,
                )
            } else {
                shell::badge("退出 0 · 通过", shell::Tone::Success, cx)
            };
            let meta = h_flex()
                .flex_shrink_0()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.6))
                .child(status_badge)
                .when_some(snap.elapsed_ms, |b, ms| {
                    b.child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{ms} ms")),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(cx.theme().muted_foreground)
                        .child(snap.cwd.display().to_string()),
                );
            let diag_locs = parse_diagnostic_locations(&snap.cwd, &snap.lines, 8);
            let mut log = v_flex()
                .id("ops-rcmd-log")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_3()
                .gap(px(2.))
                .font_family(cx.theme().mono_font_family.clone())
                .text_xs()
                .line_height(px(18.))
                .bg(cx.theme().muted.opacity(0.2));
            for line in &snap.lines {
                log = log.child(div().whitespace_normal().child(line.clone()));
            }
            right_pane = right_pane.child(meta);
            if !diag_locs.is_empty() {
                let mut loc_bar = h_flex()
                    .flex_shrink_0()
                    .px_3()
                    .py_1p5()
                    .gap_1p5()
                    .flex_wrap()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.6))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("定位："),
                    );
                for (li, (rel_label, abs_path, line_no)) in diag_locs.into_iter().enumerate() {
                    let preview_label = format!("{rel_label}:{line_no}");
                    loc_bar = loc_bar.child(
                        Button::new(("ops-rcmd-loc", li))
                            .xsmall()
                            .ghost()
                            .label(preview_label.clone())
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.preview_repo_diag_file(
                                    abs_path.clone(),
                                    preview_label.clone(),
                                    line_no,
                                    w,
                                    cx,
                                );
                            })),
                    );
                }
                right_pane = right_pane.child(loc_bar);
            }
            right_pane = right_pane.child(log);
        } else {
            right_pane = right_pane.child(shell::empty(
                "terminal",
                "等待执行",
                "在中间列表点击任意命令的「运行」即可查看实时输出、耗时与退出码。",
                cx,
            ));
        }

        let group = h_resizable("ops-repo-columns")
            .with_state(&state.panes)
            .child(
                resizable_panel()
                    .size(px(220.))
                    .flex_grow_0()
                    .size_range(px(176.)..px(320.))
                    .child(left_pane),
            )
            .child(
                resizable_panel()
                    .size_range(px(340.)..Pixels::MAX)
                    .child(center_pane),
            )
            .child(
                resizable_panel()
                    .size(px(360.))
                    .flex_grow_0()
                    .size_range(px(260.)..px(600.))
                    .child(right_pane),
            );

        shell::panel(cx)
            .flex_1()
            .w_full()
            .child(top_bar)
            .child(div().flex_1().min_h_0().w_full().child(group))
            .into_any_element()
    }

    /// 只读弹窗预览命令报错定位到的源码片段（限制 1 MiB）。
    fn preview_repo_diag_file(
        &self,
        path: PathBuf,
        title: String,
        line_no: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(meta) = std::fs::metadata(&path) else {
            return;
        };
        if !meta.is_file() || meta.len() > 1024 * 1024 {
            return;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        let ed = cx.new(|cx| {
            EditorState::new(w, cx)
                .line_number(true)
                .searchable(true)
                .soft_wrap(false)
                .default_value(text)
        });
        let jump_line = line_no.saturating_sub(1);
        ed.update(cx, |s, cx| {
            s.set_cursor_position(
                gpui_kit::component::input::Position {
                    line: jump_line as u32,
                    character: 0,
                },
                w,
                cx,
            );
        });
        w.open_dialog(cx, move |dialog, _, _| {
            dialog
                .w(px(760.))
                .title(title.clone())
                .child(Editor::new(&ed).h(px(460.)))
        });
    }
}

/// 从命令输出行中提取最多 `limit` 个位于 `cwd` 内且真实存在的 `路径:行号` 定位。
fn parse_diagnostic_locations(
    cwd: &Path,
    lines: &[String],
    limit: usize,
) -> Vec<(String, PathBuf, usize)> {
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    for line in lines {
        if found.len() >= limit {
            break;
        }
        for token in line.split_whitespace() {
            if found.len() >= limit {
                break;
            }
            let cleaned = token
                .trim_start_matches(['(', '[', '"', '\''])
                .trim_end_matches([')', ']', ',', ';', '"', '\'']);
            let mut parts = cleaned.split(':');
            let Some(path_part) = parts.next() else {
                continue;
            };
            let Some(line_part) = parts.next() else {
                continue;
            };
            if path_part.is_empty()
                || path_part.starts_with("http")
                || !path_part.contains('.')
                || !line_part.bytes().all(|b| b.is_ascii_digit())
            {
                continue;
            }
            let Ok(line_no) = line_part.parse::<usize>() else {
                continue;
            };
            if line_no == 0 {
                continue;
            }
            let candidate = Path::new(path_part);
            let abs = if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                cwd.join(candidate)
            };
            if let Ok(canon) = abs.canonicalize()
                && canon.is_file()
                && canon.starts_with(cwd)
                && seen.insert((canon.clone(), line_no))
            {
                let rel = canon
                    .strip_prefix(cwd)
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| path_part.to_owned());
                found.push((rel, canon, line_no));
            }
        }
    }
    found
}
