//! 设置中心文件读写、策略保存、作用域切换与确认对话框逻辑。

use super::*;

impl WorkspacePreview {
    /// 打开或切回当前工作区设置页，按需读取三个可选配置文件并后台测算生效策略快照。
    pub(in crate::preview) fn open_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_section(SettingsSection::Appearance, w, cx);
    }

    /// 打开设置页并直达指定分类（可选锁定单仓作用域）。
    pub(in crate::preview) fn open_settings_section_scoped(
        &mut self,
        section: SettingsSection,
        scope_repo: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_section(section, w, cx);
        if let Some(s) = &mut self.settings {
            s.scope = scope_repo.map_or(PolicyScope::Workspace, PolicyScope::Repo);
            Self::sync_mcp_prompt_area(s, w, cx);
            cx.notify();
        }
    }

    /// 打开设置页并直达指定分类。
    pub(in crate::preview) fn open_settings_section(
        &mut self,
        section: SettingsSection,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.is_none() {
            let panes = cx.new(|_| ResizableState::default());
            let discovery_editor = cx.new(|cx| EditorState::new(w, cx).line_number(true));
            let policy_editor = cx.new(|cx| EditorState::new(w, cx).line_number(true));
            let documents_editor = cx.new(|cx| EditorState::new(w, cx).line_number(true));
            let inputs = FormInputs::new(w, cx);
            let field_text_sub =
                cx.subscribe_in(&inputs.field_text, w, |v, _, event: &InputEvent, w, cx| {
                    let active = v
                        .settings
                        .as_ref()
                        .is_some_and(|s| !s.inputs.active_key.is_empty());
                    if !active {
                        return;
                    }
                    match event {
                        InputEvent::PressEnter { .. } => {
                            v.commit_active_policy_field(w, cx);
                            cx.notify();
                        }
                        InputEvent::Blur => {
                            v.commit_active_policy_field_keep_open(w, cx);
                            cx.notify();
                        }
                        _ => {}
                    }
                });
            let search_sub = cx.subscribe_in(
                &inputs.settings_search,
                w,
                |_, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                },
            );
            let mcp_prompt_sub = cx.subscribe_in(
                &inputs.mcp_prompt_area,
                w,
                |_, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                },
            );
            let appearance = self
                .workspace_db()
                .ok()
                .and_then(|db| db.load_appearance().ok())
                .unwrap_or_default();
            let ui_init = appearance.ui_font_family.clone();
            let code_init = appearance.code_font_family.clone();
            let hex_init = appearance.capsule_custom_hex.clone();
            inputs
                .ui_font
                .update(cx, |s, cx| s.set_value(ui_init, w, cx));
            inputs
                .code_font
                .update(cx, |s, cx| s.set_value(code_init, w, cx));
            inputs
                .capsule_hex
                .update(cx, |s, cx| s.set_value(hex_init, w, cx));
            let term_prefs = self.app_prefs.terminal.clone();
            inputs
                .term_shell
                .update(cx, |s, cx| s.set_value(term_prefs.shell_path, w, cx));
            inputs
                .term_lang
                .update(cx, |s, cx| s.set_value(term_prefs.lang, w, cx));
            inputs
                .term_font
                .update(cx, |s, cx| s.set_value(term_prefs.font_family, w, cx));
            let installed_fonts = {
                static FONTS: std::sync::OnceLock<Arc<Vec<String>>> = std::sync::OnceLock::new();
                Arc::clone(FONTS.get_or_init(|| {
                    let mut names = cx.text_system().all_font_names();
                    names.sort_unstable();
                    names.dedup();
                    Arc::new(names)
                }))
            };
            self.settings = Some(SettingsPage {
                section,
                panes,
                raw_mode: false,
                show_inspector: true,
                scope: PolicyScope::Workspace,
                search_filter: SettingsFilterMode::All,
                highlight_key: None,
                discovery: DiscoveryConfig::default(),
                policy: Policy::default(),
                policy_baseline: None,
                global_policy: Layer::new(),
                global_policy_baseline: Layer::new(),
                global_policy_fp: None,
                global_policy_error: None,
                global_save_seq: 0,
                preset_applying: false,
                effective_workflow_mode: (
                    gitspace_domain::policy::WorkflowMode::Lite,
                    "默认".into(),
                ),
                effective_manual_approval: (false, "默认".into()),
                effective_ops_command_policy: (
                    gitspace_domain::jobs::CommandPolicy::Strict,
                    "默认".into(),
                ),
                effective_ops_require_activation: (true, "默认".into()),
                docs: DocSettingsDraft::default(),
                doc_index_stats: None,
                external_apps: self
                    .workspace_db()
                    .ok()
                    .and_then(|db| db.load_external_apps().ok())
                    .unwrap_or_default(),
                cached_available_apps: Vec::new(),
                cached_repo_openers: BTreeMap::new(),
                probing_apps: false,
                ai_agents: self
                    .workspace_db()
                    .ok()
                    .and_then(|db| db.load_ai_agents().ok())
                    .unwrap_or_default(),
                cached_available_agents: Vec::new(),
                probing_agents: false,
                appearance,
                installed_fonts,
                ai_api_kind: gitspace_workspace::AiAgentKind::OpenAiCompat,
                ai_testing: false,
                preview: None,
                preview_loading: false,
                repo_branches: BTreeMap::new(),
                repo_checkouts: BTreeMap::new(),
                discovery_editor,
                policy_editor,
                documents_editor,
                inputs,
                _field_text_sub: field_text_sub,
                _search_sub: search_sub,
                _mcp_prompt_sub: mcp_prompt_sub,
                loaded: false,
                notice: None,
            });
        } else if let Some(s) = &mut self.settings {
            s.section = section;
            s.notice = None;
        }
        self.set_active_view(PrimaryView::Settings, cx);
        if section == SettingsSection::Automation && self.ops.is_none() {
            self.ensure_ops_loaded(w, cx);
        }
        if section == SettingsSection::ExternalApps {
            self.refresh_settings_external_apps_cache(false, w, cx);
        }
        if section == SettingsSection::AiAgents {
            self.refresh_settings_ai_agents_cache(false, w, cx);
        }
        self.load_settings_files(w, cx);
        self.refresh_settings_preview(w, cx);
        self.focus_if_active(w, cx);
        cx.notify();
    }

    /// 异步探测外部软件及各仓库打开方式并回填至 `SettingsPage` 快照。
    pub(super) fn refresh_settings_external_apps_cache(
        &mut self,
        force: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = &mut self.settings else {
            return;
        };
        if page.probing_apps {
            return;
        }
        let cfg = page.external_apps.clone();
        let policy = page.policy.clone();
        let repos: Vec<(String, PathBuf)> = self
            .session
            .profile
            .as_ref()
            .map(|prof| {
                prof.repositories
                    .iter()
                    .map(|r| {
                        (
                            r.relative_path.display().to_string(),
                            prof.workspace.root.path.join(&r.relative_path),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let global_layer = self
            .registry
            .as_ref()
            .ok()
            .and_then(|db| db.load_global_policy_layer().ok());
        page.probing_apps = true;
        let task = cx.background_spawn(async move {
            if force {
                gitspace_workspace::invalidate_installed_apps_cache();
            }
            let available = gitspace_workspace::merge_available_apps(&cfg);
            let mut per_repo = BTreeMap::new();
            for (rel, dir) in repos {
                let mut features = Vec::new();
                for name in [
                    "pom.xml",
                    "build.gradle",
                    "build.gradle.kts",
                    "package.json",
                    "pnpm-lock.yaml",
                    "pages.config.ts",
                    "manifest.config.ts",
                    "Cargo.toml",
                    "go.mod",
                ] {
                    if dir.join(name).exists() {
                        features.push(name.to_owned());
                    }
                }
                if dir.join("src/manifest.json").exists() {
                    features.push("uniapp".into());
                }
                per_repo.insert(
                    rel.clone(),
                    gitspace_workspace::resolve_repo_openers_with_global(
                        &cfg,
                        Some(&policy),
                        global_layer.as_ref(),
                        &rel,
                        &features,
                    ),
                );
            }
            (available, per_repo)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let (available, per_repo) = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if let Some(s) = &mut v.settings {
                        s.probing_apps = false;
                        s.cached_available_apps = available;
                        s.cached_repo_openers = per_repo;
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// 异步探测可用第三方 AI Agent CLI 并合并用户自定义档案。
    pub(super) fn refresh_settings_ai_agents_cache(
        &mut self,
        force: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = &mut self.settings else {
            return;
        };
        if page.probing_agents {
            return;
        }
        let cfg = page.ai_agents.clone();
        page.probing_agents = true;
        let task = cx.background_spawn(async move {
            if force {
                gitspace_workspace::invalidate_cli_agents_cache();
            }
            gitspace_workspace::merge_available_agents(&cfg)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let available = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if let Some(s) = &mut v.settings {
                        s.probing_agents = false;
                        let count = available.len();
                        s.cached_available_agents = available;
                        if force {
                            s.notice = Some((
                                format!("已完成本机 AI Agent 重新探测（共 {count} 项）"),
                                false,
                            ));
                        }
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// 静默在后台计算当前工作区策略预览并采集各仓本地分支与检出列表（供分支/目录友好下拉复用）。
    pub(in crate::preview) fn refresh_settings_preview(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(db) = self.workspace_db() else { return };
        let catalog = self.session.catalog.clone();
        let profile = self.session.profile.clone();
        if let Some(s) = &mut self.settings {
            s.preview_loading = true;
        }
        let task = cx.background_spawn(async move {
            let reader = LocalWorkspace::new(db.clone(), catalog.clone());
            let plan = preview_policy(&db, &reader, &catalog, Source::Active);
            let mut branches_map = BTreeMap::new();
            let mut checkouts_map = BTreeMap::new();
            let mut policy_err: Option<String> = None;
            if let Some(prof) = profile {
                match db.load_effective_policy_checked(prof.workspace.key) {
                    Ok(pol) => {
                        let global = db.load_global_policy_layer().ok();
                        for co in &prof.repositories {
                            let rel = co.relative_path.display().to_string();
                            if let Ok(brs) = reader.repo_local_branches(co) {
                                branches_map.insert(rel.clone(), brs);
                            }
                            let tpl_path =
                                gitspace_domain::policy::resolved_template_path_with_global(
                                    &pol,
                                    global.as_ref(),
                                    &rel,
                                );
                            if let Ok(opts) =
                                reader.repo_checkout_options_with_template(co, tpl_path.as_deref())
                            {
                                checkouts_map.insert(rel, opts);
                            }
                        }
                    }
                    Err(e) => {
                        policy_err = Some(format!("读取生效策略失败：{e}"));
                    }
                }
            }
            (plan, branches_map, checkouts_map, policy_err)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let (res, branches_map, checkouts_map, policy_err) = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if let Some(err) = policy_err {
                        v.error = Some(err);
                    }
                    if let Some(s) = &mut v.settings {
                        s.preview_loading = false;
                        if let Ok(plan) = res {
                            s.preview = Some(plan);
                        }
                        if !branches_map.is_empty() {
                            s.repo_branches = branches_map;
                        }
                        if !checkouts_map.is_empty() {
                            s.repo_checkouts = checkouts_map;
                        }
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// 将当前正在编辑的策略行输入框内容提交回内存草稿（切换行或保存前调用，杜绝静默丢稿）。
    pub(super) fn commit_active_policy_field(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.commit_active_policy_field_inner(true, w, cx);
    }

    /// 失焦时仅同步草稿值并保留编辑行展开状态，避免点击「应用 / 清空」前按钮被卸载。
    pub(super) fn commit_active_policy_field_keep_open(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_active_policy_field_inner(false, w, cx);
    }

    /// 同步终端偏好文本输入框（用于跨标签页广播刷新）。
    pub(in crate::preview) fn sync_terminal_pref_inputs(
        &mut self,
        tp: &gitspace_workspace::TerminalPrefs,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = &mut self.settings else {
            return;
        };
        let sh = tp.shell_path.clone();
        let lg = tp.lang.clone();
        let ft = tp.font_family.clone();
        page.inputs
            .term_shell
            .update(cx, |s, cx| s.set_value(sh, w, cx));
        page.inputs
            .term_lang
            .update(cx, |s, cx| s.set_value(lg, w, cx));
        page.inputs
            .term_font
            .update(cx, |s, cx| s.set_value(ft, w, cx));
    }

    /// 切换作用域或离开表单前自动提交尚未点击「应用」的 `mcp.prompt` 多行草稿。
    pub(super) fn commit_mcp_prompt_if_dirty(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some((draft, stored)) = self.settings.as_ref().map(|s| {
            let draft = s.inputs.mcp_prompt_area.read(cx).value().trim().to_owned();
            let stored = policy_layer_from(&s.global_policy, &s.policy, &s.scope)
                .and_then(|l| l.get("mcp.prompt"))
                .and_then(|ov| match ov {
                    Override::Set(v) => v.first().map(|x| x.trim().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            (draft, stored)
        }) else {
            return;
        };
        if draft == stored || draft.len() > 2048 {
            return;
        }
        self.mutate_policy(w, cx, |global, pol, scope| {
            let ov = if draft.is_empty() {
                Override::Clear
            } else {
                Override::Set(vec![draft])
            };
            policy_layer_mut_from(global, pol, scope).insert("mcp.prompt".into(), ov);
        });
    }

    /// 同步 `mcp.prompt` 多行文本框与当前编辑作用域保持一致。
    pub(super) fn sync_mcp_prompt_area(
        page: &SettingsPage,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cur = policy_layer_from(&page.global_policy, &page.policy, &page.scope)
            .and_then(|l| l.get("mcp.prompt"))
            .and_then(|ov| match ov {
                Override::Set(v) => v.first().cloned(),
                _ => None,
            })
            .unwrap_or_default();
        page.inputs
            .mcp_prompt_area
            .update(cx, |s, cx| s.set_value(cur, w, cx));
    }

    /// 提交当前策略行草稿；`clear_active` 为 `false` 时跳过空值覆盖继承的副作用。
    fn commit_active_policy_field_inner(
        &mut self,
        clear_active: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((key, as_list, raw, has_explicit)) = self.settings.as_ref().and_then(|s| {
            if s.inputs.active_key.is_empty() {
                return None;
            }
            let has_explicit = policy_layer_from(&s.global_policy, &s.policy, &s.scope)
                .and_then(|l| l.get(&s.inputs.active_key))
                .is_some();
            Some((
                s.inputs.active_key.clone(),
                s.inputs.active_as_list,
                s.inputs.field_text.read(cx).value().to_string(),
                has_explicit,
            ))
        }) else {
            return;
        };
        let vals = if as_list {
            split_csv(&raw)
        } else {
            let t = raw.trim();
            if t.is_empty() {
                vec![]
            } else {
                vec![t.to_owned()]
            }
        };
        let numeric_bounds = match key.as_str() {
            "mcp.audit_days" => Some((1i64, 365i64, "天")),
            "mcp.timeout_minutes" => Some((5, 480, "分钟")),
            "review.snapshot_bytes" => Some((0, 1_048_576, "字节")),
            "task.slug_max_chars" => Some((4, 32, "字")),
            _ => None,
        };
        if let Some((min, max, unit)) = numeric_bounds
            && let Some(first) = vals.first()
        {
            match first.parse::<i64>() {
                Ok(n) if (min..=max).contains(&n) => {}
                _ => {
                    if let Some(s) = &mut self.settings {
                        s.notice = Some((
                            format!("字段 `{key}` 须为 {min}–{max} {unit}之间的整数"),
                            true,
                        ));
                        cx.notify();
                    }
                    return;
                }
            }
        }
        if !clear_active {
            let unchanged = self.settings.as_ref().is_some_and(|s| {
                match policy_layer_from(&s.global_policy, &s.policy, &s.scope)
                    .and_then(|l| l.get(&key))
                {
                    Some(Override::Set(prev)) => prev == &vals,
                    None | Some(Override::Inherit) => vals.is_empty() && !has_explicit,
                    _ => false,
                }
            });
            if unchanged {
                return;
            }
        }
        self.mutate_policy(w, cx, |global, pol, scope| {
            let ov = if vals.is_empty() {
                Override::Clear
            } else {
                Override::Set(vals)
            };
            policy_layer_mut_from(global, pol, scope).insert(key, ov);
        });
        if clear_active && let Some(s) = &mut self.settings {
            s.inputs.active_key.clear();
            s.inputs.active_as_list = false;
        }
    }

    /// 将当前策略草稿写入 `policy.json` 并在设置页内弹出轻量确认框，确认后立即启用并联动刷新 Ops / Git。
    pub(super) fn save_and_confirm_policy_dialog(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_active_policy_field(w, cx);
        self.commit_mcp_prompt_if_dirty(w, cx);
        let Some(key) = self.workspace_key() else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        if let Some(page) = &mut self.settings
            && !page.raw_mode
        {
            Self::sync_editors_from_models(page, w, cx);
        }
        let Some(raw) = self
            .settings
            .as_ref()
            .map(|p| p.policy_editor.read(cx).value().to_string())
        else {
            return;
        };
        let catalog = self.session.catalog.clone();
        let db_bg = db.clone();
        let raw_saved = raw.clone();
        let task = cx.background_spawn(async move {
            db_bg.save_policy_draft_text(key, &raw)?;
            let reader = LocalWorkspace::new(db_bg.clone(), catalog.clone());
            let plan = preview_policy(&db_bg, &reader, &catalog, Source::Draft)?;
            Ok::<_, io::Error>(plan)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(key) {
                        return;
                    }
                    match res {
                        Ok(plan) => {
                            if let Some(s) = &mut v.settings
                                && let Ok(pol) = LocalRegistry::parse_policy(&raw_saved)
                            {
                                s.policy_baseline = Some(pol);
                            }
                            v.open_inline_policy_confirm_dialog(plan, w, cx);
                        }
                        Err(e) => {
                            if let Some(s) = &mut v.settings {
                                s.notice = Some((format!("保存并校验策略失败 · {e}"), true));
                            }
                            v.error = Some(format!("保存并校验策略失败 · {e}"));
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    /// 供运维「设为默认目录」与 Git「标记为构建生成文件」复用的单仓策略写入与确认入口。
    pub(in crate::preview) fn update_repo_policy_override(
        &mut self,
        repo_rel: String,
        field: &'static str,
        value: Option<Override>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.workspace_key() else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        let unsaved_settings_pol = self.settings.as_ref().map(|s| s.policy.clone());
        let catalog = self.session.catalog.clone();
        let db_bg = db.clone();
        let task = cx.background_spawn(async move {
            let mut pol = match unsaved_settings_pol {
                Some(p) => p,
                None => gitspace_workspace::repo_ops::read_ops_policy(&db_bg, key)?,
            };
            let layer = pol.repositories.entry(repo_rel).or_default();
            match value {
                Some(ov) => {
                    layer.insert(field.into(), ov);
                }
                None => {
                    layer.remove(field);
                }
            }
            pol.repositories.retain(|_, l| !l.is_empty());
            let raw = LocalRegistry::format_policy(&pol);
            db_bg.save_policy_draft_text(key, &raw)?;
            let reader = LocalWorkspace::new(db_bg.clone(), catalog.clone());
            let plan = preview_policy(&db_bg, &reader, &catalog, Source::Draft)?;
            Ok::<_, io::Error>((pol, plan))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(key) {
                        return;
                    }
                    match res {
                        Ok((pol, plan)) => {
                            if let Some(s) = &mut v.settings {
                                s.policy_baseline = Some(pol.clone());
                                s.policy = pol;
                                Self::sync_editors_from_models(s, w, cx);
                            }
                            v.open_inline_policy_confirm_dialog(plan, w, cx);
                        }
                        Err(e) => {
                            v.error = Some(format!("更新策略失败 · {e}"));
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    /// 将当前 Git 仓库的指定相对路径追加进 `git.generated_files` 并进入内联确认流。
    pub(in crate::preview) fn append_repo_generated_file(
        &mut self,
        rel_path: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.workspace_key() else {
            return;
        };
        let Some(checkout) = self.git.as_ref().map(|g| g.query.checkout.clone()) else {
            return;
        };
        // 若当前在链接工作树中查看变更，映射回主检出登记仓键，避免写入 `.worktrees/...` 无效键。
        let repo_rel = self
            .session
            .profile
            .as_ref()
            .and_then(|prof| {
                prof.repositories
                    .iter()
                    .find(|co| co.repo.common.path == checkout.repo.common.path)
                    .map(|co| co.relative_path.display().to_string())
            })
            .unwrap_or_else(|| checkout.relative_path.display().to_string());
        let Ok(db) = self.workspace_db() else { return };
        let unsaved_settings_pol = self.settings.as_ref().map(|s| s.policy.clone());
        let db_bg = db.clone();
        let repo_bg = repo_rel.clone();
        let norm = rel_path.trim().replace('\\', "/");
        let task = cx.background_spawn(async move {
            let pol = match unsaved_settings_pol {
                Some(p) => p,
                None => gitspace_workspace::repo_ops::read_ops_policy(&db_bg, key)?,
            };
            let global = db_bg.load_global_policy_layer().ok();
            let mut list = gitspace_domain::policy::resolved_generated_files_with_global(
                &pol,
                global.as_ref(),
                &repo_bg,
            );
            if !norm.is_empty() && !list.contains(&norm) {
                list.push(norm);
            }
            Ok::<_, io::Error>(list)
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(key) {
                        return;
                    }
                    match res {
                        Ok(list) => v.update_repo_policy_override(
                            repo_rel,
                            "git.generated_files",
                            Some(Override::Set(list)),
                            w,
                            cx,
                        ),
                        Err(e) => {
                            v.error = Some(format!("读取策略草稿失败：{e}"));
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    /// 格式化单条 `Override` 供覆盖预览与冲突明细直观展示。
    pub(super) fn format_override_preview(ov: Option<&Override>) -> String {
        match ov {
            None | Some(Override::Inherit) => "继承默认".into(),
            Some(Override::Clear) => "清空".into(),
            Some(Override::Disable) => "已禁用".into(),
            Some(Override::Set(vs)) if vs.is_empty() => "（空）".into(),
            Some(Override::Set(vs)) => vs.join(" "),
            Some(Override::Use(provider)) => format!("使用提供方 {provider}"),
        }
    }

    /// 轻量内联策略启用确认弹窗（列出全部冲突明细，支持定位与一键移除冲突项后重新核对）。
    fn open_inline_policy_confirm_dialog(
        &mut self,
        plan: PolicyPlan,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut conflict_items: Vec<(String, String, String, String)> = Vec::new();
        let mut conflict_repos: BTreeSet<String> = BTreeSet::new();
        for row in plan.repositories() {
            if !row.proposed.conflicted() {
                continue;
            }
            let repo_rel = row.checkout.relative_path.display().to_string();
            conflict_repos.insert(repo_rel.clone());
            for (k, res) in &row.proposed.fields {
                if let Some(reason) = &res.conflict {
                    let (_, label) = super::policy::policy_field_meta(k);
                    conflict_items.push((repo_rel.clone(), k.clone(), label, reason.clone()));
                }
            }
        }
        let conflicts = conflict_repos.len();
        let removable_keys: Vec<(String, String)> = self
            .settings
            .as_ref()
            .map(|s| {
                let mut pairs = Vec::new();
                for (repo, key, _, _) in &conflict_items {
                    if s.policy
                        .repositories
                        .get(repo)
                        .is_some_and(|l| l.contains_key(key))
                        || s.policy.workspace.contains_key(key)
                    {
                        pairs.push((repo.clone(), key.clone()));
                    }
                }
                pairs
            })
            .unwrap_or_default();
        let has_removable = !removable_keys.is_empty();
        let affected = plan.affected();
        let can_apply = plan.can_apply();
        let desc = if conflicts > 0 {
            format!(
                "检测到 {conflicts} 个仓库共 {} 项策略冲突，请核对下方阻因并修复后再启用。",
                conflict_items.len()
            )
        } else if !can_apply {
            "当前草稿与已生效策略一致，无需重复启用。".to_owned()
        } else {
            format!("影响 {affected} 个仓库 · 仅更新本区策略并写入审计，不执行 Git 或安装命令。")
        };
        let plan_slot = Rc::new(RefCell::new(Some(plan)));
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let plan_slot = plan_slot.clone();
            let owner = owner.clone();
            let cancel = Button::new("pol-inline-cancel")
                .small()
                .label(if can_apply && conflicts == 0 {
                    "取消"
                } else {
                    "关闭"
                })
                .on_click(|_, w, cx| w.close_dialog(cx));
            let mut footer = DialogFooter::new().child(cancel);
            if conflicts > 0 {
                let o_prev = owner.clone();
                footer = footer.child(
                    Button::new("pol-inline-preview")
                        .small()
                        .outline()
                        .label("在配置预览查看")
                        .on_click(move |_, w, cx| {
                            w.close_dialog(cx);
                            let _ = o_prev.update(cx, |v, cx| {
                                v.load_policy(Source::Draft, w, cx);
                            });
                        }),
                );
                if has_removable {
                    let o_fix = owner.clone();
                    let rm_list = removable_keys.clone();
                    footer = footer.child(
                        Button::new("pol-inline-rm-conflicts")
                            .small()
                            .primary()
                            .label("移除全部冲突项并重新核对")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                let rm_list = rm_list.clone();
                                let _ = o_fix.update(cx, |v, cx| {
                                    let Some(key) = v.workspace_key() else {
                                        return;
                                    };
                                    let Ok(db) = v.workspace_db() else { return };
                                    let Some(s) = &mut v.settings else { return };
                                    for (repo, fk) in &rm_list {
                                        let removed_from_repo = s
                                            .policy
                                            .repositories
                                            .get_mut(repo)
                                            .and_then(|layer| layer.remove(fk))
                                            .is_some();
                                        if !removed_from_repo {
                                            s.policy.workspace.remove(fk);
                                        }
                                    }
                                    s.policy.repositories.retain(|_, l| !l.is_empty());
                                    let raw = LocalRegistry::format_policy(&s.policy);
                                    Self::sync_editors_from_models(s, w, cx);
                                    let next_pol = s.policy.clone();
                                    let catalog = v.session.catalog.clone();
                                    let task = cx.background_spawn(async move {
                                        db.save_policy_draft_text(key, &raw)?;
                                        let reader =
                                            LocalWorkspace::new(db.clone(), catalog.clone());
                                        let next_plan =
                                            preview_policy(&db, &reader, &catalog, Source::Draft)?;
                                        Ok::<_, io::Error>((next_pol, next_plan))
                                    });
                                    cx.spawn_in(w, async move |owner, cx| {
                                        let res = task.await;
                                        let _ = cx.update(|w, cx| {
                                            let _ = owner.update(cx, |v, cx| {
                                                if v.workspace_key() != Some(key) {
                                                    return;
                                                }
                                                match res {
                                                    Ok((pol, next_plan)) => {
                                                        if let Some(s) = &mut v.settings {
                                                            s.policy_baseline = Some(pol.clone());
                                                            s.policy = pol;
                                                            Self::sync_editors_from_models(
                                                                s, w, cx,
                                                            );
                                                        }
                                                        v.open_inline_policy_confirm_dialog(
                                                            next_plan, w, cx,
                                                        );
                                                    }
                                                    Err(e) => {
                                                        v.error = Some(format!(
                                                            "移除冲突项后重新核对失败 · {e}"
                                                        ));
                                                        cx.notify();
                                                    }
                                                }
                                            });
                                        });
                                    })
                                    .detach();
                                });
                            }),
                    );
                }
            } else if can_apply {
                let o_confirm = owner.clone();
                let confirm = Button::new("pol-inline-confirm")
                    .small()
                    .primary()
                    .label("确认生效")
                    .on_click(move |_, w, cx| {
                        let Some(plan) = plan_slot.borrow_mut().take() else {
                            return;
                        };
                        w.close_dialog(cx);
                        let _ = o_confirm.update(cx, |v, cx| {
                            let catalog = v.session.catalog.clone();
                            v.run("启用工作区策略", None, w, cx, move |db| {
                                let reader = LocalWorkspace::new(db.clone(), catalog);
                                confirm_policy(&db, &reader, plan)
                                    .map(|receipt| Outcome::Applied(Box::new(receipt)))
                            });
                        });
                    });
                footer = footer.child(confirm);
            }
            let mut body = v_flex().w_full().gap_2();
            if conflicts > 0 {
                let mut list = v_flex()
                    .id("pol-conflict-list")
                    .w_full()
                    .max_h(px(280.))
                    .overflow_y_scroll()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(cx.theme().danger.opacity(0.35))
                    .bg(cx.theme().danger.opacity(0.05));
                for (i, (repo_rel, fk, label, reason)) in conflict_items.iter().enumerate() {
                    let o_loc = owner.clone();
                    let loc_repo = repo_rel.clone();
                    let loc_sec = section_for_policy_key(fk);
                    let fk_jump = fk.clone();
                    list = list.child(
                        h_flex()
                            .w_full()
                            .px_3()
                            .py_2()
                            .gap_2()
                            .items_start()
                            .when(i > 0, |r| {
                                r.border_t_1().border_color(cx.theme().danger.opacity(0.2))
                            })
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .flex_wrap()
                                            .items_center()
                                            .child(shell::badge(
                                                repo_rel.clone(),
                                                shell::Tone::Danger,
                                                cx,
                                            ))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(label.clone()),
                                            )
                                            .child(
                                                div()
                                                    .font_family(
                                                        cx.theme().mono_font_family.clone(),
                                                    )
                                                    .text_size(
                                                        crate::themes::type_scale(cx).caption,
                                                    )
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(fk.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().danger)
                                            .whitespace_normal()
                                            .child(reason.clone()),
                                    ),
                            )
                            .child(
                                Button::new(("pol-conflict-loc", i))
                                    .xsmall()
                                    .outline()
                                    .label("去定位")
                                    .on_click(move |_, w, cx| {
                                        w.close_dialog(cx);
                                        let r = loc_repo.clone();
                                        let hkey = fk_jump.clone();
                                        let _ = o_loc.update(cx, |v, cx| {
                                            if let Some(s) = &mut v.settings {
                                                s.scope = PolicyScope::Repo(r);
                                                s.section = loc_sec;
                                                s.highlight_key = Some(hkey);
                                                Self::sync_mcp_prompt_area(s, w, cx);
                                                cx.notify();
                                            }
                                        });
                                    }),
                            ),
                    );
                }
                body = body.child(list);
            }
            dialog
                .width(px(if conflicts > 0 { 620. } else { 460. }))
                .title("确认启用策略草稿")
                .description(desc.clone())
                .when(conflicts > 0, |d| d.child(body))
                .footer(footer)
        });
    }

    /// 将当前结构化配置同步回 JSON 编辑器，保持双模式单一真源。
    pub(super) fn sync_editors_from_models(
        page: &SettingsPage,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let d = LocalRegistry::format_discovery(&page.discovery);
        let p = LocalRegistry::format_policy(&page.policy);
        let doc = LocalRegistry::format_documents_settings(&page.docs);
        page.discovery_editor
            .update(cx, |s, cx| s.set_value(d, w, cx));
        page.policy_editor.update(cx, |s, cx| s.set_value(p, w, cx));
        page.documents_editor
            .update(cx, |s, cx| s.set_value(doc, w, cx));
    }

    /// 在 JSON 原文切回表单时重新解析，解析失败则停留在原文模式并报错提示。
    pub(super) fn parse_editors_into_models(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(page) = &mut self.settings else {
            return true;
        };
        let d_raw = page.discovery_editor.read(cx).value().to_string();
        let p_raw = page.policy_editor.read(cx).value().to_string();
        let doc_raw = page.documents_editor.read(cx).value().to_string();
        match LocalRegistry::parse_discovery(&d_raw) {
            Ok(cfg) => page.discovery = cfg,
            Err(e) => {
                page.notice = Some((e.to_string(), true));
                return false;
            }
        }
        match LocalRegistry::parse_policy(&p_raw) {
            Ok(pol) => page.policy = pol,
            Err(e) => {
                page.notice = Some((e.to_string(), true));
                return false;
            }
        }
        match LocalRegistry::parse_documents_settings(&doc_raw) {
            Ok(doc) => {
                page.docs = doc;
                page.inputs.sync_docs(&page.docs, w, cx);
            }
            Err(e) => {
                page.notice = Some((e.to_string(), true));
                return false;
            }
        }
        Self::sync_mcp_prompt_area(page, w, cx);
        page.notice = None;
        true
    }

    /// 异步更新设置页中缓存的 SQLite 索引统计摘要。
    pub(in crate::preview) fn set_doc_index_stats(
        &mut self,
        stats: IndexStats,
        cx: &mut Context<Self>,
    ) {
        if let Some(page) = &mut self.settings {
            page.doc_index_stats = Some(stats);
            cx.notify();
        }
    }

    /// 将「文档与知识库」表单输入框同步并校验到 `page.docs` 模型。
    pub(super) fn flush_doc_inputs_to_model(
        page: &mut SettingsPage,
        cx: &App,
    ) -> Result<(), String> {
        let root = page.inputs.doc_root.read(cx).value().trim().to_owned();
        page.docs.root = (!root.is_empty()).then_some(root);
        page.docs.layout.requirements = page.inputs.doc_req.read(cx).value().trim().to_owned();
        page.docs.layout.knowledge = page.inputs.doc_know.read(cx).value().trim().to_owned();
        page.docs.layout.primary = page.inputs.doc_primary.read(cx).value().trim().to_owned();
        page.docs.layout.review = page.inputs.doc_review.read(cx).value().trim().to_owned();
        page.docs.layout.id_prefix = page.inputs.doc_prefix.read(cx).value().trim().to_owned();
        page.docs.layout.folder_pattern = page.inputs.doc_folder.read(cx).value().trim().to_owned();
        page.docs.layout.archive_dir = page.inputs.doc_archive.read(cx).value().trim().to_owned();
        let split_csv = |s: &str| -> Vec<String> {
            s.split([',', '，'])
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .collect()
        };
        let width_raw = page.inputs.doc_session_width.read(cx).value();
        let width = width_raw
            .trim()
            .parse::<u8>()
            .map_err(|_| "编号位数须为有效整数".to_owned())?;
        page.docs.layout.session_docs.number_width = width;
        let start_raw = page.inputs.doc_session_start.read(cx).value();
        let start = start_raw
            .trim()
            .parse::<u16>()
            .map_err(|_| "起始序号须为有效整数".to_owned())?;
        page.docs.layout.session_docs.start_index = start;
        page.docs.layout.session_docs.separator =
            page.inputs.doc_session_sep.read(cx).value().to_string();
        page.docs.layout.project_dirs = split_csv(&page.inputs.doc_project_dirs.read(cx).value());
        page.docs.layout.exclude_dirs = split_csv(&page.inputs.doc_exclude_dirs.read(cx).value());
        page.docs.layout.hidden_dirs = split_csv(&page.inputs.doc_hidden_dirs.read(cx).value());
        page.docs.layout.script_extensions =
            split_csv(&page.inputs.doc_script_exts.read(cx).value())
                .into_iter()
                .map(|e| e.trim_start_matches('.').to_ascii_lowercase())
                .filter(|e| !e.is_empty())
                .collect();
        page.docs.layout.requirement_template =
            page.inputs.doc_req_tpl.read(cx).value().to_string();
        page.docs.layout.knowledge_template = page.inputs.doc_know_tpl.read(cx).value().to_string();
        page.docs
            .layout
            .validate()
            .map_err(|e| format!("文档布局校验失败 · {e}"))
    }

    /// 异步读取本区 `discovery.json`、`policy.json`、`documents.json` 并解析为表单对象。
    pub(super) fn load_settings_files(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.workspace_key() else {
            return;
        };
        let entry = self.session.profile.as_ref().map(|p| p.workspace.clone());
        let Ok(db) = self.workspace_db() else { return };
        let task = cx.background_spawn(async move {
            let discovery = db.read_discovery_text(key)?;
            let policy = db.read_policy_draft_text(key)?;
            let documents = db.read_documents_settings_text(key)?;
            let global_loaded = db.load_global_policy_layer_with_fingerprint();
            let effective_workflow_mode = match db.effective_workflow_mode(key) {
                Ok(pair) => pair,
                Err(e) => (
                    gitspace_domain::policy::WorkflowMode::Lite,
                    format!("策略异常：{e}"),
                ),
            };
            let effective_manual = match db.effective_manual_project_approval(key) {
                Ok(pair) => pair,
                Err(e) => (true, format!("策略异常（已保护）：{e}")),
            };
            let effective_cmd_policy = match db.effective_ops_command_policy(key, ".") {
                Ok(pair) => pair,
                Err(e) => (
                    gitspace_domain::jobs::CommandPolicy::Strict,
                    format!("策略异常：{e}"),
                ),
            };
            let effective_cmd_activation = match db.effective_ops_require_command_activation(key) {
                Ok(pair) => pair,
                Err(e) => (true, format!("策略异常（已保护）：{e}")),
            };
            let idx_stats = match entry {
                Some(entry) => match db.inspect_vault(&entry) {
                    Ok(VaultStatus::Ready(v)) => Some(v.index_stats()),
                    _ => None,
                },
                None => None,
            };
            let ext_ai = (
                db.load_external_apps().unwrap_or_default(),
                db.load_ai_agents().unwrap_or_default(),
            );
            Ok::<_, io::Error>((
                discovery,
                policy,
                documents,
                global_loaded.map_err(|e| e.to_string()),
                effective_workflow_mode,
                effective_manual,
                effective_cmd_policy,
                effective_cmd_activation,
                idx_stats,
                ext_ai,
            ))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let result = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(key) {
                        return;
                    }
                    if let Some(page) = &mut v.settings {
                        let (ext, ai) = match result {
                            Ok((
                                d,
                                p,
                                doc,
                                global_loaded,
                                effective_workflow_mode,
                                effective_manual,
                                effective_cmd_policy,
                                effective_cmd_activation,
                                idx_stats,
                                pair,
                            )) => {
                                page.doc_index_stats = idx_stats;
                                match global_loaded {
                                    Ok((layer, fp)) => {
                                        page.global_policy_baseline = layer.clone();
                                        page.global_policy = layer;
                                        page.global_policy_fp = Some(fp);
                                        page.global_policy_error = None;
                                    }
                                    Err(err) => {
                                        page.global_policy_error = Some(err.clone());
                                        page.notice = Some((
                                            format!("全局策略文件异常（已保护，禁止覆盖）：{err}"),
                                            true,
                                        ));
                                    }
                                }
                                page.effective_workflow_mode = effective_workflow_mode.clone();
                                page.effective_manual_approval = effective_manual.clone();
                                page.effective_ops_command_policy = effective_cmd_policy;
                                page.effective_ops_require_activation = effective_cmd_activation;
                                if let Some(b) = &mut v.board {
                                    b.set_workflow_mode(
                                        effective_workflow_mode.0,
                                        effective_workflow_mode.1,
                                    );
                                    b.set_approval_policy(effective_manual.0, effective_manual.1);
                                }
                                page.discovery_editor
                                    .update(cx, |s, cx| s.set_value(d.clone(), w, cx));
                                page.policy_editor
                                    .update(cx, |s, cx| s.set_value(p.clone(), w, cx));
                                page.documents_editor
                                    .update(cx, |s, cx| s.set_value(doc.clone(), w, cx));
                                if let Ok(cfg) = LocalRegistry::parse_discovery(&d) {
                                    page.discovery = cfg;
                                }
                                if let Ok(pol) = LocalRegistry::parse_policy(&p) {
                                    page.policy_baseline = Some(pol.clone());
                                    page.policy = pol;
                                }
                                if let Ok(ds) = LocalRegistry::parse_documents_settings(&doc) {
                                    page.docs = ds;
                                    page.inputs.sync_docs(&page.docs, w, cx);
                                }
                                Self::sync_mcp_prompt_area(page, w, cx);
                                page.loaded = true;
                                pair
                            }
                            Err(e) => {
                                page.notice = Some((format!("读取配置失败 · {e}"), true));
                                (Default::default(), Default::default())
                            }
                        };
                        page.external_apps = ext;
                        let prompt = ai.commit_prompt.clone();
                        page.ai_agents = ai;
                        page.inputs
                            .ai_commit_prompt
                            .update(cx, |s, cx| s.set_value(prompt, w, cx));
                        let tp = v.app_prefs.terminal.clone();
                        page.inputs
                            .term_shell
                            .update(cx, |s, cx| s.set_value(tp.shell_path, w, cx));
                        page.inputs
                            .term_lang
                            .update(cx, |s, cx| s.set_value(tp.lang, w, cx));
                        page.inputs
                            .term_font
                            .update(cx, |s, cx| s.set_value(tp.font_family, w, cx));
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// 校验并保存指定配置文件。
    pub(super) fn save_config_file(
        &mut self,
        target: &'static str,
        preview_after: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.workspace_key() else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        let was_raw = self.settings.as_ref().is_some_and(|p| p.raw_mode);
        if !was_raw && target == "policy" {
            self.commit_active_policy_field(w, cx);
            self.commit_mcp_prompt_if_dirty(w, cx);
        }
        if let Some(page) = &mut self.settings
            && !page.raw_mode
        {
            if target == "documents"
                && let Err(msg) = Self::flush_doc_inputs_to_model(page, cx)
            {
                page.notice = Some((msg, true));
                cx.notify();
                return;
            }
            Self::sync_editors_from_models(page, w, cx);
        }
        let Some(page) = &self.settings else { return };
        let raw = match target {
            "discovery" => page.discovery_editor.read(cx).value().to_string(),
            "policy" => page.policy_editor.read(cx).value().to_string(),
            "documents" => page.documents_editor.read(cx).value().to_string(),
            _ => return,
        };
        let raw_for_sync = raw.clone();
        let db_save = db.clone();
        let task = cx.background_spawn(async move {
            match target {
                "discovery" => {
                    db_save.save_discovery_text(key, &raw)?;
                    Ok::<_, io::Error>("发现配置已保存，重新扫描仓库后生效。")
                }
                "policy" => {
                    db_save.save_policy_draft_text(key, &raw)?;
                    Ok("策略草稿已保存，请核对生效来源后确认启用。")
                }
                "documents" => {
                    db_save.save_documents_settings_text(key, &raw)?;
                    Ok("文档库设置已保存。")
                }
                _ => Ok(""),
            }
        });
        cx.spawn_in(w, async move |owner, cx| {
            let result = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(key) {
                        return;
                    }
                    match result {
                        Ok(msg) => {
                            if let Some(page) = &mut v.settings {
                                match target {
                                    "discovery" if was_raw => {
                                        if let Ok(cfg) =
                                            LocalRegistry::parse_discovery(&raw_for_sync)
                                        {
                                            page.discovery = cfg;
                                        }
                                    }
                                    // 无论表单模式还是 JSON 模式，保存草稿后都必须刷新基线，避免脏态失真。
                                    "policy" => {
                                        if let Ok(pol) = LocalRegistry::parse_policy(&raw_for_sync)
                                        {
                                            page.policy_baseline = Some(pol.clone());
                                            if was_raw {
                                                page.policy = pol;
                                            }
                                        }
                                    }
                                    "documents" if was_raw => {
                                        if let Ok(ds) =
                                            LocalRegistry::parse_documents_settings(&raw_for_sync)
                                        {
                                            page.docs = ds;
                                            page.inputs.sync_docs(&page.docs, w, cx);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            if target == "documents" {
                                v.board = None;
                                v.cached_shelf = None;
                                if let Some(entry) =
                                    v.session.profile.as_ref().map(|p| p.workspace.clone())
                                {
                                    let db_bg = db.clone();
                                    let need_desk = v.desk.is_some();
                                    let reload_task = cx.background_spawn(async move {
                                        match db_bg.inspect_vault(&entry)? {
                                            VaultStatus::Ready(vault) => {
                                                let (watcher, warning) = if need_desk {
                                                    match vault.watch() {
                                                        Ok(watch) => (Some(Arc::new(watch)), None),
                                                        Err(e) => (
                                                            None,
                                                            Some(format!(
                                                                "监听不可用，定时校对 · {e}"
                                                            )),
                                                        ),
                                                    }
                                                } else {
                                                    (None, None)
                                                };
                                                let shelf = if need_desk {
                                                    Some(Arc::new(vault.refresh(None, false)?))
                                                } else {
                                                    None
                                                };
                                                let stats = vault.index_stats();
                                                Ok::<_, io::Error>(Some((
                                                    vault, watcher, warning, shelf, stats,
                                                )))
                                            }
                                            VaultStatus::Proposed(_) => Ok(None),
                                        }
                                    });
                                    cx.spawn(async move |owner_bg, cx| {
                                        let reload_res = reload_task.await;
                                        let _ = owner_bg.update(cx, |v, cx| {
                                            if v.workspace_key() != Some(key) {
                                                return;
                                            }
                                            match reload_res {
                                                Ok(Some((
                                                    vault,
                                                    watcher,
                                                    warning,
                                                    shelf,
                                                    stats,
                                                ))) => {
                                                    if let Some(page) = &mut v.settings {
                                                        page.doc_index_stats = Some(stats);
                                                    }
                                                    if let Some(shelf) = shelf
                                                        && v.desk.is_some()
                                                    {
                                                        v.hot_reload_desk_vault(
                                                            vault, watcher, warning, shelf, cx,
                                                        );
                                                    }
                                                }
                                                Ok(None) => {
                                                    if let Some(page) = &mut v.settings {
                                                        page.doc_index_stats = None;
                                                    }
                                                    v.desk = None;
                                                }
                                                Err(e) => {
                                                    let err_msg = format!("重载文档库失败 · {e}");
                                                    if let Some(d) = &mut v.desk {
                                                        d.frozen = Some(err_msg.clone());
                                                    }
                                                    if let Some(page) = &mut v.settings {
                                                        page.notice = Some((err_msg, true));
                                                    }
                                                }
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .detach();
                                }
                            }
                            if let Some(page) = &mut v.settings {
                                page.notice = Some((msg.to_owned(), false));
                            }
                            if preview_after {
                                v.load_policy(Source::Draft, w, cx);
                            } else {
                                v.refresh_settings_preview(w, cx);
                            }
                        }
                        Err(e) => {
                            if let Some(page) = &mut v.settings {
                                page.notice = Some((format!("保存失败 · {e}"), true));
                            }
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 批量保存当前全局默认层全部修改（CAS 校验 + 广播 `GlobalPolicyChanged`）。
    pub(super) fn save_global_policy_layer_all(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.commit_active_policy_field(w, cx);
        self.commit_mcp_prompt_if_dirty(w, cx);
        let Some(key) = self.workspace_key() else {
            return;
        };
        let Ok(global_db) = self.registry.as_ref().cloned() else {
            return;
        };
        let Some(page) = &mut self.settings else {
            return;
        };
        if !page.loaded {
            page.notice = Some(("正在加载全局策略，请稍候".into(), true));
            cx.notify();
            return;
        }
        if let Some(err) = page.global_policy_error.clone() {
            page.notice = Some((
                format!("全局策略文件异常，已阻止覆盖，请先修复或重置：{err}"),
                true,
            ));
            cx.notify();
            return;
        }
        if page.global_policy_fp.is_none() {
            page.notice = Some(("全局策略尚未完成校验读取，请刷新设置页后重试".into(), true));
            cx.notify();
            return;
        }
        page.global_save_seq = page.global_save_seq.wrapping_add(1).max(1);
        let req_seq = page.global_save_seq;
        let expected_fp = page.global_policy_fp.clone();
        let next_bg = page.global_policy.clone();
        let task = cx.background_spawn(async move {
            let new_fp =
                global_db.save_global_policy_layer_checked(&next_bg, expected_fp.as_ref())?;
            let eff_wf_mode = match global_db.effective_workflow_mode(key) {
                Ok(pair) => pair,
                Err(e) => (
                    gitspace_domain::policy::WorkflowMode::Lite,
                    format!("策略异常：{e}"),
                ),
            };
            let eff_manual = match global_db.effective_manual_project_approval(key) {
                Ok(pair) => pair,
                Err(e) => (true, format!("策略异常（已保护）：{e}")),
            };
            let eff_cmd_policy = match global_db.effective_ops_command_policy(key, ".") {
                Ok(pair) => pair,
                Err(e) => (
                    gitspace_domain::jobs::CommandPolicy::Strict,
                    format!("策略异常：{e}"),
                ),
            };
            let eff_cmd_activation = match global_db.effective_ops_require_command_activation(key) {
                Ok(pair) => pair,
                Err(e) => (true, format!("策略异常（已保护）：{e}")),
            };
            Ok::<_, io::Error>((
                next_bg,
                new_fp,
                eff_wf_mode,
                eff_manual,
                eff_cmd_policy,
                eff_cmd_activation,
            ))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if res.is_ok() {
                        cx.emit(WorkspaceEvent::GlobalPolicyChanged);
                    }
                    if v.workspace_key() != Some(key) {
                        return;
                    }
                    let is_latest = v
                        .settings
                        .as_ref()
                        .is_some_and(|p| p.global_save_seq == req_seq);
                    if !is_latest {
                        return;
                    }
                    match res {
                        Ok((
                            saved,
                            new_fp,
                            eff_wf_mode,
                            eff_manual,
                            eff_cmd_policy,
                            eff_cmd_activation,
                        )) => {
                            if let Some(page) = &mut v.settings {
                                let cnt = saved.len();
                                // 仅更新基线与指纹，避免覆盖保存飞行期间用户继续修改的草稿。
                                page.global_policy_baseline = saved;
                                page.global_policy_fp = Some(new_fp);
                                page.global_policy_error = None;
                                page.effective_workflow_mode = eff_wf_mode.clone();
                                page.effective_manual_approval = eff_manual.clone();
                                page.effective_ops_command_policy = eff_cmd_policy;
                                page.effective_ops_require_activation = eff_cmd_activation;
                                page.notice = Some((
                                    format!(
                                        "已保存全局默认策略（共 {cnt} 项），已广播全部工作区。"
                                    ),
                                    false,
                                ));
                            }
                            if let Some(b) = &mut v.board {
                                b.set_workflow_mode(eff_wf_mode.0, eff_wf_mode.1);
                                b.set_approval_policy(eff_manual.0, eff_manual.1);
                            }
                            v.refresh_settings_preview(w, cx);
                        }
                        Err(e) => {
                            if let Some(page) = &mut v.settings {
                                page.notice = Some((format!("保存全局默认策略失败 · {e}"), true));
                            }
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 修改当前编辑作用域的策略字段：全局层不改写 `policy.json` 草稿编辑器，工作区/单仓层即时同步。
    pub(super) fn mutate_policy(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Layer, &mut Policy, &PolicyScope),
    ) {
        let Some(page) = &mut self.settings else {
            return;
        };
        let is_global = page.scope.is_global();
        f(&mut page.global_policy, &mut page.policy, &page.scope);
        if !is_global {
            page.policy.repositories.retain(|_, l| !l.is_empty());
            let p = LocalRegistry::format_policy(&page.policy);
            page.policy_editor.update(cx, |s, cx| s.set_value(p, w, cx));
        }
        page.notice = None;
        cx.notify();
    }

    /// 重置已损坏的 `global-policy.json` 为空默认层（绕过损坏指纹校验，广播跨标签页刷新）。
    pub(super) fn reset_corrupt_global_policy_layer(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.workspace_key() else {
            return;
        };
        let Ok(global_db) = self.registry.as_ref().cloned() else {
            return;
        };
        let req_seq = if let Some(page) = &mut self.settings {
            page.global_save_seq = page.global_save_seq.wrapping_add(1).max(1);
            Some(page.global_save_seq)
        } else {
            None
        };
        let task = cx.background_spawn(async move {
            let empty = Layer::new();
            let new_fp = global_db.save_global_policy_layer_checked(&empty, None)?;
            let eff_wf_mode = global_db.effective_workflow_mode(key).unwrap_or_else(|e| {
                (
                    gitspace_domain::policy::WorkflowMode::Standard,
                    format!("策略异常（已收紧为标准模式）：{e}"),
                )
            });
            let eff_manual = global_db
                .effective_manual_project_approval(key)
                .unwrap_or_else(|e| (true, format!("策略异常（已保护）：{e}")));
            let eff_cmd_policy = global_db
                .effective_ops_command_policy(key, ".")
                .unwrap_or_else(|e| {
                    (
                        gitspace_domain::jobs::CommandPolicy::Strict,
                        format!("策略异常：{e}"),
                    )
                });
            let eff_cmd_activation = global_db
                .effective_ops_require_command_activation(key)
                .unwrap_or_else(|e| (true, format!("策略异常（已保护）：{e}")));
            Ok::<_, io::Error>((
                empty,
                new_fp,
                eff_wf_mode,
                eff_manual,
                eff_cmd_policy,
                eff_cmd_activation,
            ))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if res.is_ok() {
                        cx.emit(WorkspaceEvent::GlobalPolicyChanged);
                    }
                    if v.workspace_key() != Some(key) {
                        return;
                    }
                    if let Some(want) = req_seq
                        && v.settings
                            .as_ref()
                            .is_some_and(|p| p.global_save_seq != want)
                    {
                        return;
                    }
                    match res {
                        Ok((
                            saved,
                            new_fp,
                            eff_wf_mode,
                            eff_manual,
                            eff_cmd_policy,
                            eff_cmd_activation,
                        )) => {
                            if let Some(page) = &mut v.settings {
                                page.global_policy_baseline = saved.clone();
                                page.global_policy = saved;
                                page.global_policy_fp = Some(new_fp);
                                page.global_policy_error = None;
                                page.effective_workflow_mode = eff_wf_mode.clone();
                                page.effective_manual_approval = eff_manual.clone();
                                page.effective_ops_command_policy = eff_cmd_policy;
                                page.effective_ops_require_activation = eff_cmd_activation;
                                Self::sync_mcp_prompt_area(page, w, cx);
                                page.notice =
                                    Some(("已重置损坏的全局策略文件为默认空层。".into(), false));
                            }
                            if let Some(b) = &mut v.board {
                                b.set_workflow_mode(eff_wf_mode.0, eff_wf_mode.1);
                                b.set_approval_policy(eff_manual.0, eff_manual.1);
                            }
                            v.refresh_settings_preview(w, cx);
                        }
                        Err(e) => {
                            if let Some(page) = &mut v.settings {
                                page.notice = Some((format!("重置全局策略失败 · {e}"), true));
                            }
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 切换三层作用域前自动提交活动输入并同步多行编辑框。
    pub(super) fn switch_policy_scope(
        &mut self,
        next: PolicyScope,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_active_policy_field(w, cx);
        self.commit_mcp_prompt_if_dirty(w, cx);
        if let Some(s) = &mut self.settings {
            s.scope = next;
            s.inputs.active_list_key.clear();
            Self::sync_mcp_prompt_area(s, w, cx);
            cx.notify();
        }
    }
}
