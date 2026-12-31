//! 设置页「工作区、工作树与文档策略」分区视图。

use super::*;
use gitspace_application::Registry as _;

impl WorkspacePreview {
    /// 返回当前作用域下可供下拉选择的本地分支（工作区/全局层合并各仓去重并限制前 40 项）。
    fn branch_choices_for(page: &SettingsPage) -> Vec<String> {
        if let Some(repo) = page.scope.repo() {
            return page.repo_branches.get(repo).cloned().unwrap_or_default();
        }
        let mut set = BTreeSet::new();
        for brs in page.repo_branches.values() {
            for br in brs {
                set.insert(br.clone());
            }
        }
        set.into_iter().take(40).collect()
    }

    /// 弹出确认框后再执行一键预设覆盖，避免误触冲掉手工配置。
    fn confirm_apply_preset(
        &mut self,
        kind: gitspace_workspace::PresetProfile,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        let title = kind.title().to_owned();
        w.open_alert_dialog(cx, move |d, _, _| {
            let o = owner.clone();
            d.width(px(440.))
                .title(format!("确认套用预设 · {title}"))
                .description(
                    "将依据当前仓库技术栈重新生成 discovery.json 与 policy.json 草稿（已保存的 CI/CD 配置保留不变）。是否继续？",
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("preset-confirm-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("preset-confirm-ok")
                                .small()
                                .primary()
                                .label("确认套用")
                                .on_click(move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        v.apply_preset_profile(kind, w, cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 切换文档表单开关/芯片前将文本框草稿回写模型，防止 `sync_editors_from_models` 覆盖未保存文本。
    fn flush_doc_inputs_best_effort(page: &mut SettingsPage, cx: &App) {
        let root = page.inputs.doc_root.read(cx).value().trim().to_owned();
        page.docs.root = (!root.is_empty()).then_some(root);
        let req = page.inputs.doc_req.read(cx).value().trim().to_owned();
        if !req.is_empty() {
            page.docs.layout.requirements = req;
        }
        let know = page.inputs.doc_know.read(cx).value().trim().to_owned();
        if !know.is_empty() {
            page.docs.layout.knowledge = know;
        }
        let prim = page.inputs.doc_primary.read(cx).value().trim().to_owned();
        if !prim.is_empty() {
            page.docs.layout.primary = prim;
        }
        let rev = page.inputs.doc_review.read(cx).value().trim().to_owned();
        if !rev.is_empty() {
            page.docs.layout.review = rev;
        }
        page.docs.layout.id_prefix = page.inputs.doc_prefix.read(cx).value().trim().to_owned();
        let fld = page.inputs.doc_folder.read(cx).value().trim().to_owned();
        if !fld.is_empty() {
            page.docs.layout.folder_pattern = fld;
        }
        let arc = page.inputs.doc_archive.read(cx).value().trim().to_owned();
        if !arc.is_empty() {
            page.docs.layout.archive_dir = arc;
        }
        if let Ok(w) = page
            .inputs
            .doc_session_width
            .read(cx)
            .value()
            .trim()
            .parse::<u8>()
        {
            page.docs.layout.session_docs.number_width = w;
        }
        if let Ok(st) = page
            .inputs
            .doc_session_start
            .read(cx)
            .value()
            .trim()
            .parse::<u16>()
        {
            page.docs.layout.session_docs.start_index = st;
        }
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
    }

    /// 后台只读扫描本区所有已登记仓库清单与本地分支，一键生成并写入发现配置、策略草稿与本地 CI/CD 配置。
    fn apply_preset_profile(
        &mut self,
        kind: gitspace_workspace::PresetProfile,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.workspace_key() else {
            return;
        };
        let Ok(db) = self.workspace_db() else { return };
        let expected_catalog = self.session.catalog.clone();
        let Some(prof) = self.session.profile.clone() else {
            return;
        };
        if let Some(s) = &mut self.settings {
            if s.preset_applying {
                return;
            }
            s.preset_applying = true;
            s.notice = Some((
                format!("正在按当前仓库自动生成「{}」…", kind.title()),
                false,
            ));
            cx.notify();
        }
        let task = cx.background_spawn(async move {
            let live_catalog = db.load()?;
            if !live_catalog.same_workspace_entry(&expected_catalog, key) {
                return Err(io::Error::other(
                    "当前工作区登记或仓库列表已变化，请刷新后重试",
                ));
            }
            let port = LocalWorkspace::new(db.clone(), live_catalog);
            let mut repos = Vec::new();
            for co in &prof.repositories {
                let rel = co.relative_path.display().to_string();
                let abs = prof.workspace.root.path.join(&co.relative_path);
                let head_branch = port
                    .repo_checkout_options(co)
                    .ok()
                    .and_then(|list| list.into_iter().find(|c| c.is_primary).map(|c| c.branch))
                    .filter(|b| !b.starts_with("游离 "));
                let branches = port.repo_local_branches(co).unwrap_or_default();
                repos.push((rel, abs, head_branch, branches));
            }
            let generated = gitspace_workspace::generate_workspace_preset(
                kind,
                &prof.workspace.root.path,
                &repos,
            );
            let disc_text = LocalRegistry::format_discovery(&generated.discovery);
            let pol_text = LocalRegistry::format_policy(&generated.policy);
            // 已存在的流水线由 CI/CD 编辑器维护，工作区预设只为首次初始化提供配置。
            let live_before_write = db.load()?;
            if !live_before_write.same_workspace_entry(&expected_catalog, key) {
                return Err(io::Error::other("扫描期间工作区登记已变化，已中止套用预设"));
            }
            let existing = db.load_cicd_config_v2(key)?;
            let mut summary = generated.summary.clone();
            if existing.revision.is_some() {
                summary.push_str(" · 保留已保存的 CI/CD 配置");
            } else {
                let seed = gitspace_workspace::cicd::v2::migrate_v1_to_v2(&generated.cicd);
                db.persist_cicd_checked(key, &seed)?;
            }
            db.save_discovery_text(key, &disc_text)?;
            db.save_policy_draft_text(key, &pol_text)?;
            let mut bound_docs = None;
            let docs_settings_exists = db.document_settings(key).exists();
            let knowledge_dir = prof.workspace.root.path.join("knowledge");
            let expected_knowledge_canon = prof
                .workspace
                .root
                .path
                .canonicalize()
                .ok()
                .map(|r| r.join("knowledge"));
            if !docs_settings_exists
                && matches!(
                    db.inspect_vault(&prof.workspace),
                    Ok(gitspace_workspace::VaultStatus::Proposed(_))
                )
                && knowledge_dir.is_dir()
                && expected_knowledge_canon.is_some()
                && knowledge_dir.canonicalize().ok() == expected_knowledge_canon
            {
                let layout = gitspace_domain::documents::Layout {
                    id_prefix: "REQ".into(),
                    ..gitspace_domain::documents::Layout::default()
                };
                if let Ok(_vault) =
                    db.bind_existing_vault(&prof.workspace, knowledge_dir.clone(), layout.clone())
                {
                    let doc_text = db.read_documents_settings_text(key).ok();
                    let draft = DocSettingsDraft {
                        schema_version: 1,
                        root: Some(knowledge_dir.display().to_string()),
                        layout,
                    };
                    bound_docs = Some((draft, doc_text));
                    summary.push_str(" · 已自动关联文档库 knowledge");
                }
            }
            Ok::<_, io::Error>((generated, disc_text, pol_text, summary, bound_docs))
        });
        cx.spawn_in(w, async move |owner, cx| {
            let res = task.await;
            let _ = cx.update(|w, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if v.workspace_key() != Some(key) {
                        return;
                    }
                    if let Some(page) = &mut v.settings {
                        page.preset_applying = false;
                    }
                    match res {
                        Ok((generated, disc_text, pol_text, summary, bound_docs)) => {
                            if let Some((draft, doc_text)) = bound_docs {
                                // 清空旧会话缓存，切到「需求」或「文档」立即按新绑定载入。
                                v.board = None;
                                v.desk = None;
                                if let Some(page) = &mut v.settings {
                                    page.docs = draft;
                                    page.inputs.sync_docs(&page.docs, w, cx);
                                    if let Some(raw) = doc_text {
                                        page.documents_editor
                                            .update(cx, |s, cx| s.set_value(raw, w, cx));
                                    }
                                }
                            }
                            if let Some(page) = &mut v.settings {
                                page.discovery = generated.discovery;
                                page.policy = generated.policy;
                                page.policy_baseline = Some(page.policy.clone());
                                page.discovery_editor
                                    .update(cx, |s, cx| s.set_value(disc_text, w, cx));
                                page.policy_editor
                                    .update(cx, |s, cx| s.set_value(pol_text, w, cx));
                                page.notice = Some((summary.clone(), false));
                            }
                            v.receipt = Some(summary);
                            v.refresh_settings_preview(w, cx);
                        }
                        Err(e) => {
                            if let Some(page) = &mut v.settings {
                                page.notice = Some((format!("套用预设失败 · {e}"), true));
                            }
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 结构化发现配置卡片视图。
    pub(super) fn settings_workspace(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        let excludes: Vec<String> = match page.discovery.workspace.get("scan.exclude") {
            Some(Override::Set(list)) => list.clone(),
            _ => vec![
                "node_modules".into(),
                "target".into(),
                "dist".into(),
                "vendor".into(),
                "build".into(),
                "__pycache__".into(),
            ],
        };
        let repo_count = self
            .session
            .profile
            .as_ref()
            .map_or(0, |p| p.repositories.len());
        let ws_card = card(
            format!("当前工作区 · 已登记 {repo_count} 仓"),
            None,
            Some(
                Button::new("set-rescan")
                    .small()
                    .outline()
                    .icon(shell::icon("refresh-cw").size(px(13.)))
                    .label("重新扫描")
                    .on_click(cx.listener(|v, _, w, cx| {
                        if let Some(p) = &v.session.profile {
                            v.scan(p.workspace.root.path.clone(), w, cx);
                        }
                    }))
                    .into_any_element(),
            ),
            cx,
        )
        .child(
            div()
                .px_4()
                .py_2p5()
                .font_family(cx.theme().mono_font_family.clone())
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(
                    self.session
                        .profile
                        .as_ref()
                        .map(|p| p.workspace.root.path.display().to_string())
                        .unwrap_or_else(|| "未打开工作区".into()),
                ),
        );

        let mut excl_chips = h_flex().gap_1p5().flex_wrap();
        for (i, dir_name) in excludes.iter().enumerate() {
            let rm = dir_name.clone();
            excl_chips = excl_chips.child(
                Button::new(("rm-excl", i))
                    .xsmall()
                    .outline()
                    .rounded(px(6.))
                    .label(dir_name.clone())
                    .icon(shell::icon("x").size(px(11.)))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        if let Some(s) = &mut v.settings {
                            let mut list = match s.discovery.workspace.get("scan.exclude") {
                                Some(Override::Set(l)) => l.clone(),
                                _ => vec![
                                    "node_modules".into(),
                                    "target".into(),
                                    "dist".into(),
                                    "vendor".into(),
                                    "build".into(),
                                    "__pycache__".into(),
                                ],
                            };
                            list.retain(|x| x != &rm);
                            s.discovery
                                .workspace
                                .insert("scan.exclude".into(), Override::Set(list));
                            Self::sync_editors_from_models(s, w, cx);
                            cx.notify();
                        }
                    })),
            );
        }
        let excl_card = card(
            "扫描排除目录",
            Some("跳过依赖产物目录以加速仓库发现（scan.exclude）。"),
            Some(
                Button::new("reset-excl")
                    .xsmall()
                    .ghost()
                    .label("恢复默认")
                    .on_click(cx.listener(|v, _, w, cx| {
                        if let Some(s) = &mut v.settings {
                            s.discovery.workspace.remove("scan.exclude");
                            Self::sync_editors_from_models(s, w, cx);
                            cx.notify();
                        }
                    }))
                    .into_any_element(),
            ),
            cx,
        )
        .child(div().px_4().py_3().child(excl_chips))
        .child(
            h_flex()
                .px_4()
                .pb_3()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(&page.inputs.exclude_dir).small()),
                )
                .child(
                    Button::new("add-excl")
                        .small()
                        .outline()
                        .label("添加目录")
                        .on_click(cx.listener(|v, _, w, cx| {
                            if let Some(s) = &mut v.settings {
                                let name = s.inputs.exclude_dir.read(cx).value().trim().to_owned();
                                if !name.is_empty() {
                                    let mut list = match s.discovery.workspace.get("scan.exclude") {
                                        Some(Override::Set(l)) => l.clone(),
                                        _ => vec![
                                            "node_modules".into(),
                                            "target".into(),
                                            "dist".into(),
                                            "vendor".into(),
                                            "build".into(),
                                            "__pycache__".into(),
                                        ],
                                    };
                                    if !list.contains(&name) {
                                        list.push(name);
                                    }
                                    s.discovery
                                        .workspace
                                        .insert("scan.exclude".into(), Override::Set(list));
                                    s.inputs
                                        .exclude_dir
                                        .update(cx, |i, cx| i.set_value("", w, cx));
                                    Self::sync_editors_from_models(s, w, cx);
                                    cx.notify();
                                }
                            }
                        })),
                ),
        );

        let mut prov_card = card(
            "自定义自动装配提供方",
            Some("命中条件文件后，自定义提供方将自动接管并让默认实现退让。"),
            None,
            cx,
        );
        if page.discovery.providers.is_empty() {
            prov_card = prov_card.child(
                div()
                    .px_4()
                    .py_3()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("暂无自定义提供方；当前使用内置规则自动识别仓库工具链。"),
            );
        } else {
            for (i, p) in page.discovery.providers.iter().enumerate() {
                prov_card = prov_card.child(card_row(
                    format!("{}  ·  {}", p.id, p.field),
                    format!(
                        "条件：{} · 优先级 {} · 值：{}",
                        if p.requires.is_empty() {
                            "无".into()
                        } else {
                            p.requires.join(", ")
                        },
                        p.priority,
                        p.values.join(", ")
                    ),
                    h_flex()
                        .gap_1()
                        .child(
                            Button::new(("edit-prov", i))
                                .xsmall()
                                .ghost()
                                .label("编辑")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_provider_edit_dialog(i, w, cx);
                                })),
                        )
                        .child(
                            Button::new(("rm-prov", i))
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("trash").size(px(13.)))
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    if let Some(s) = &mut v.settings
                                        && i < s.discovery.providers.len()
                                    {
                                        s.discovery.providers.remove(i);
                                        Self::sync_editors_from_models(s, w, cx);
                                        cx.notify();
                                    }
                                })),
                        ),
                    false,
                    cx,
                ));
            }
        }
        prov_card = prov_card.child(
            v_flex()
                .px_4()
                .py_3()
                .gap_2()
                .bg(cx.theme().muted.opacity(0.2))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.prov_id).small()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.prov_field).small()),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.prov_req).small()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&page.inputs.prov_val).small()),
                        )
                        .child(
                            div()
                                .w(px(72.))
                                .child(Input::new(&page.inputs.prov_priority).small()),
                        )
                        .child(
                            Button::new("add-prov")
                                .small()
                                .outline()
                                .label("新增")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    if let Some(s) = &mut v.settings {
                                        let id =
                                            s.inputs.prov_id.read(cx).value().trim().to_owned();
                                        let field =
                                            s.inputs.prov_field.read(cx).value().trim().to_owned();
                                        let requires =
                                            split_csv(&s.inputs.prov_req.read(cx).value());
                                        let values = split_csv(&s.inputs.prov_val.read(cx).value());
                                        let priority = s
                                            .inputs
                                            .prov_priority
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .parse::<i32>()
                                            .unwrap_or(10);
                                        if !id.is_empty() && !field.is_empty() && !values.is_empty()
                                        {
                                            s.discovery.providers.push(Provider {
                                                id,
                                                field,
                                                requires,
                                                priority,
                                                values,
                                            });
                                            for inp in [
                                                &s.inputs.prov_id,
                                                &s.inputs.prov_field,
                                                &s.inputs.prov_req,
                                                &s.inputs.prov_val,
                                            ] {
                                                inp.update(cx, |i, cx| i.set_value("", w, cx));
                                            }
                                            s.inputs
                                                .prov_priority
                                                .update(cx, |i, cx| i.set_value("10", w, cx));
                                            Self::sync_editors_from_models(s, w, cx);
                                            cx.notify();
                                        }
                                    }
                                })),
                        ),
                ),
        );

        let mut presets_grid = v_flex().p_3().gap_2();
        let all_presets = gitspace_workspace::PresetProfile::ALL;
        for chunk in all_presets.chunks(2) {
            let mut row = h_flex().w_full().gap_2().items_stretch();
            for pk in chunk.iter().copied() {
                let badge = pk.badge();
                let is_rec = pk == gitspace_workspace::PresetProfile::FullstackFixedTemplate;
                row = row.child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .p_3()
                        .gap_1p5()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(if is_rec {
                            cx.theme().primary.opacity(0.45)
                        } else {
                            cx.theme().border
                        })
                        .bg(if is_rec {
                            cx.theme().primary.opacity(0.03)
                        } else {
                            cx.theme().muted.opacity(0.18)
                        })
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(pk.title()),
                                )
                                .when_some(badge, |h, b| {
                                    h.child(shell::badge(
                                        b,
                                        if is_rec {
                                            shell::Tone::Primary
                                        } else {
                                            shell::Tone::Neutral
                                        },
                                        cx,
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .line_height(px(17.))
                                .text_color(cx.theme().muted_foreground)
                                .child(pk.desc()),
                        )
                        .child(
                            h_flex().justify_end().pt_1().child(
                                Button::new(("apply-preset", pk as usize))
                                    .xsmall()
                                    .when(is_rec, |b| b.primary())
                                    .when(!is_rec, |b| b.outline())
                                    .label("一键套用")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.confirm_apply_preset(pk, w, cx);
                                    })),
                            ),
                        ),
                );
            }
            presets_grid = presets_grid.child(row);
        }
        let presets_card = card(
            "场景预设 · 一键智能自动装配",
            Some("根据当前已登记仓库的真实技术栈清单与本地分支自动生成发现、策略与 CI/CD 配置，无需手工逐项填写。"),
            None,
            cx,
        )
        .child(presets_grid);

        v_flex()
            .flex_1()
            .min_h_0()
            .child(scroll_column(
                "settings-ws-scroll",
                vec![
                    ws_card.into_any_element(),
                    presets_card.into_any_element(),
                    excl_card.into_any_element(),
                    prov_card.into_any_element(),
                ],
                cx,
            ))
            .child(
                shell::footer_bar(cx)
                    .px_4()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("保存前自动校验结构，不会修改任何业务仓库。"),
                    )
                    .child(
                        Button::new("set-disc-save")
                            .small()
                            .primary()
                            .label("保存发现配置")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.save_config_file("discovery", false, w, cx);
                            })),
                    ),
            )
    }

    /// 原地编辑自定义自动装配提供方对话框。
    fn open_provider_edit_dialog(&mut self, idx: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self
            .settings
            .as_ref()
            .and_then(|s| s.discovery.providers.get(idx))
            .cloned()
        else {
            return;
        };
        let id_in = cx.new(|cx| InputState::new(w, cx).default_value(p.id.clone()));
        let field_in = cx.new(|cx| InputState::new(w, cx).default_value(p.field.clone()));
        let req_in = cx.new(|cx| InputState::new(w, cx).default_value(p.requires.join(", ")));
        let val_in = cx.new(|cx| InputState::new(w, cx).default_value(p.values.join(", ")));
        let prio_in = cx.new(|cx| InputState::new(w, cx).default_value(p.priority.to_string()));
        let owner = cx.weak_entity();
        w.open_dialog(cx, move |dialog, _, cx| {
            let (i_ok, f_ok, r_ok, v_ok, p_ok) = (
                id_in.clone(),
                field_in.clone(),
                req_in.clone(),
                val_in.clone(),
                prio_in.clone(),
            );
            let o_ok = owner.clone();
            dialog
                .w(px(520.))
                .title(format!("编辑提供方 · {}", p.id))
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(div().flex_1().child(Input::new(&id_in).small()))
                                .child(div().flex_1().child(Input::new(&field_in).small()))
                                .child(div().w(px(80.)).child(Input::new(&prio_in).small())),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("条件文件（逗号分隔）"),
                                )
                                .child(Input::new(&req_in).small()),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("取值（逗号分隔）"),
                                )
                                .child(Input::new(&val_in).small()),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("prov-edit-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("prov-edit-save")
                                .small()
                                .primary()
                                .label("保存")
                                .on_click(move |_, w, cx| {
                                    let id = i_ok.read(cx).value().trim().to_owned();
                                    let field = f_ok.read(cx).value().trim().to_owned();
                                    let requires = split_csv(&r_ok.read(cx).value());
                                    let values = split_csv(&v_ok.read(cx).value());
                                    let priority =
                                        p_ok.read(cx).value().trim().parse::<i32>().unwrap_or(10);
                                    if id.is_empty() || field.is_empty() || values.is_empty() {
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let _ = o_ok.update(cx, |v, cx| {
                                        if let Some(s) = &mut v.settings
                                            && let Some(item) = s.discovery.providers.get_mut(idx)
                                        {
                                            *item = Provider {
                                                id,
                                                field,
                                                requires,
                                                priority,
                                                values,
                                            };
                                            Self::sync_editors_from_models(s, w, cx);
                                            cx.notify();
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    /// 分支角色、模板挂载与任务工作树命名规则。
    pub(super) fn settings_worktrees(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        let pack = page.policy.pack;
        let layer = policy_layer_from(&page.global_policy, &page.policy, &page.scope);
        let cur_place = layer.and_then(|l| l.get("template.placement"));
        let cur_when = layer.and_then(|l| l.get("sync.when"));
        let cur_method = layer.and_then(|l| l.get("sync.method"));
        let cur_auto_sync = layer.and_then(|l| l.get("worktree.auto_sync_init_files"));
        let cur_slug_style = layer.and_then(|l| l.get("task.slug_style"));

        let preset_card = if page.scope.is_global() {
            card(
                "全局默认工作树策略",
                Some("预设包与一键多仓装配仅作用于具体工作区；在此处维护跨工作区默认继承项。"),
                None,
                cx,
            )
        } else {
            card(
                "预设与模板挂载",
                None,
                Some(
                    Button::new("wt-quick-preset")
                        .xsmall()
                        .outline()
                        .icon(shell::icon("rocket").size(px(12.)))
                        .label("一键装配全栈多仓预设")
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.confirm_apply_preset(
                                gitspace_workspace::PresetProfile::FullstackFixedTemplate,
                                w,
                                cx,
                            );
                        }))
                        .into_any_element(),
                ),
                cx,
            )
            .child(card_row(
                "基础预设包",
                "提供开箱即用的分支角色与默认命名规则，可按仓差量覆盖。",
                {
                    let packs = [Pack::General, Pack::Fixed, Pack::GitFlow, Pack::TrunkBased];
                    let cur_idx = packs.iter().position(|&p| p == pack).unwrap_or(0);
                    let owner = cx.weak_entity();
                    shell::segmented_bar(
                        "wt-pack-seg",
                        &["通用", "固定模板", "Git Flow", "主干开发"],
                        cur_idx,
                        move |ix, w, cx| {
                            let pk = packs[ix];
                            let _ = owner.update(cx, |v, cx| {
                                v.mutate_policy(w, cx, |_, pol, _| pol.pack = pk);
                            });
                        },
                    )
                },
                false,
                cx,
            ))
        }
        .child(card_row(
            "模板放置方式",
            "选择仅引用、固定模板树、主目录或直取上游。",
            {
                let cur_idx = super::policy_placement_index(cur_place);
                let vals = ["reference", "fixed", "primary", "direct"];
                let owner = cx.weak_entity();
                let seg = shell::segmented_bar_opt(
                    "wt-pl-seg",
                    &["仅引用", "固定树", "主目录", "直取"],
                    cur_idx,
                    move |ix, w, cx| {
                        let u = vals[ix].to_owned();
                        let _ = owner.update(cx, |v, cx| {
                            v.mutate_policy(w, cx, |global, pol, scope| {
                                policy_layer_mut_from(global, pol, scope)
                                    .insert("template.placement".into(), Override::Use(u.clone()));
                            });
                        });
                    },
                );
                h_flex().gap_1().child(seg).when(cur_place.is_some(), |b| {
                    b.child(
                        Button::new("wt-pl-inh")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("rotate-ccw").size(px(12.)))
                            .tooltip("恢复继承")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    policy_layer_mut_from(global, pol, scope)
                                        .remove("template.placement");
                                });
                            })),
                    )
                })
            },
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "template.path",
            "固定模板目录",
            "支持 {repo} 占位符。",
            false,
            false,
            cx,
        ))
        .child(card_row(
            "建树自动同步初始化文件",
            "新建或迁移工作树时自动按 init.copy / init.link 白名单同步（worktree.auto_sync_init_files）。",
            {
                let cur_idx = match cur_auto_sync {
                    None | Some(Override::Inherit) => Some(0),
                    Some(Override::Set(l)) if l.first().map(String::as_str) == Some("false") => {
                        Some(2)
                    }
                    Some(Override::Set(l)) if l.first().map(String::as_str) == Some("true") => {
                        Some(1)
                    }
                    Some(Override::Disable) => Some(2),
                    _ => None,
                };
                let owner = cx.weak_entity();
                shell::segmented_bar_opt(
                    "wt-auto-sync-seg",
                    &["继承", "开启", "关闭"],
                    cur_idx,
                    move |ix, w, cx| {
                        let _ = owner.update(cx, |v, cx| {
                            v.mutate_policy(w, cx, |global, pol, scope| {
                                let l = policy_layer_mut_from(global, pol, scope);
                                match ix {
                                    0 => {
                                        l.remove("worktree.auto_sync_init_files");
                                    }
                                    1 => {
                                        l.insert(
                                            "worktree.auto_sync_init_files".into(),
                                            Override::Set(vec!["true".into()]),
                                        );
                                    }
                                    _ => {
                                        l.insert(
                                            "worktree.auto_sync_init_files".into(),
                                            Override::Set(vec!["false".into()]),
                                        );
                                    }
                                }
                            });
                        });
                    },
                )
            },
            false,
            cx,
        ))
        .child(card_row(
            "默认工作目录",
            "运维与 Git 首开时默认选中的检出目录（checkout.default）。",
            {
                let cur_val = resolve_effective_raw_with_global(
                    &page.global_policy,
                    &page.policy,
                    &page.scope,
                    "checkout.default",
                );
                let cur_ov = layer.and_then(|l| l.get("checkout.default"));
                let opts = page
                    .scope
                    .repo()
                    .and_then(|r| page.repo_checkouts.get(r))
                    .cloned()
                    .unwrap_or_default();
                let ws_root = self
                    .session
                    .profile
                    .as_ref()
                    .map(|p| p.workspace.root.path.clone());
                let owner = cx.weak_entity();
                let cur_co_tip = cur_val.clone();
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("wt-default-co-menu")
                            .xsmall()
                            .outline()
                            .tooltip(cur_co_tip)
                            .label(if cur_val.starts_with('（') || cur_val.is_empty() {
                                "自动（默认主检出） ▾".to_owned()
                            } else {
                                let short: String = cur_val.chars().take(30).collect();
                                if cur_val.chars().count() > 30 {
                                    format!("{short}… ▾")
                                } else {
                                    format!("{cur_val} ▾")
                                }
                            })
                            .dropdown_menu(move |mut menu, _, _| {
                                let o_auto = owner.clone();
                                menu =
                                    menu.item(PopupMenuItem::new("自动（默认主检出）").on_click(
                                        move |_, w, cx| {
                                            let _ = o_auto.update(cx, |v, cx| {
                                                v.mutate_policy(w, cx, |global, pol, scope| {
                                                    policy_layer_mut_from(global, pol, scope)
                                                        .remove("checkout.default");
                                                });
                                            });
                                        },
                                    ));
                                for (lbl, val) in [
                                    ("主检出 (primary)", "primary"),
                                    ("模板环境 (template)", "template"),
                                ] {
                                    let o_p = owner.clone();
                                    let v_str = val.to_owned();
                                    menu = menu.item(PopupMenuItem::new(lbl).on_click(
                                        move |_, w, cx| {
                                            let _ = o_p.update(cx, |v, cx| {
                                                v.mutate_policy(w, cx, |global, pol, scope| {
                                                    policy_layer_mut_from(global, pol, scope)
                                                        .insert(
                                                            "checkout.default".into(),
                                                            Override::Set(vec![v_str.clone()]),
                                                        );
                                                });
                                            });
                                        },
                                    ));
                                }
                                if !opts.is_empty() {
                                    menu = menu.separator();
                                    for opt in &opts {
                                        if let Some(wr) = ws_root.as_deref()
                                            && let Ok(rel) = opt.path.strip_prefix(wr)
                                        {
                                            let rel_s =
                                                rel.display().to_string().replace('\\', "/");
                                            let o_wt = owner.clone();
                                            let label = opt.label.clone();
                                            menu = menu.item(
                                                PopupMenuItem::new(format!("{label} ({rel_s})"))
                                                    .on_click(move |_, w, cx| {
                                                        let _ = o_wt.update(cx, |v, cx| {
                                                            v.mutate_policy(
                                                                w,
                                                                cx,
                                                                |global, pol, scope| {
                                                                    policy_layer_mut_from(
                                                                        global, pol, scope,
                                                                    )
                                                                    .insert(
                                                                        "checkout.default".into(),
                                                                        Override::Set(vec![
                                                                            rel_s.clone(),
                                                                        ]),
                                                                    );
                                                                },
                                                            );
                                                        });
                                                    }),
                                            );
                                        }
                                    }
                                }
                                menu.scrollable(true).max_h(px(360.))
                            }),
                    )
                    .when(cur_ov.is_some(), |b| {
                        b.child(
                            Button::new("wt-default-co-inh")
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("rotate-ccw").size(px(12.)))
                                .tooltip("恢复继承")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.mutate_policy(w, cx, |global, pol, scope| {
                                        policy_layer_mut_from(global, pol, scope)
                                            .remove("checkout.default");
                                    });
                                })),
                        )
                    })
            },
            false,
            cx,
        ))
        .child(card_row(
            "上游同步时机",
            "何时提示预览并同步上游分支。",
            {
                let vals = ["before_create", "notify_only", "per_plan"];
                let cur_idx = match cur_when {
                    Some(Override::Set(l)) => l
                        .first()
                        .and_then(|s| vals.iter().position(|&v| v == s.as_str())),
                    _ => None,
                };
                let owner = cx.weak_entity();
                h_flex()
                    .gap_1()
                    .child(shell::segmented_bar_opt(
                        "wt-when-seg",
                        &["建树前", "仅提醒", "逐仓选"],
                        cur_idx,
                        move |ix, w, cx| {
                            let u = vals[ix].to_owned();
                            let _ = owner.update(cx, |v, cx| {
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    policy_layer_mut_from(global, pol, scope)
                                        .insert("sync.when".into(), Override::Set(vec![u.clone()]));
                                });
                            });
                        },
                    ))
                    .when(cur_when.is_some(), |b| {
                        b.child(
                            Button::new("wt-when-inh")
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("rotate-ccw").size(px(12.)))
                                .tooltip("恢复继承")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.mutate_policy(w, cx, |global, pol, scope| {
                                        policy_layer_mut_from(global, pol, scope)
                                            .remove("sync.when");
                                    });
                                })),
                        )
                    })
            },
            false,
            cx,
        ))
        .child(card_row(
            "上游同步方式",
            "选择合并、仅快进或获准后变基。",
            {
                let vals = ["merge", "ff_only", "rebase"];
                let cur_idx = match cur_method {
                    Some(Override::Set(l)) => l
                        .first()
                        .and_then(|s| vals.iter().position(|&v| v == s.as_str())),
                    _ => None,
                };
                let owner = cx.weak_entity();
                h_flex()
                    .gap_1()
                    .child(shell::segmented_bar_opt(
                        "wt-mth-seg",
                        &["合并", "仅快进", "变基"],
                        cur_idx,
                        move |ix, w, cx| {
                            let u = vals[ix].to_owned();
                            let _ = owner.update(cx, |v, cx| {
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    policy_layer_mut_from(global, pol, scope).insert(
                                        "sync.method".into(),
                                        Override::Set(vec![u.clone()]),
                                    );
                                });
                            });
                        },
                    ))
                    .when(cur_method.is_some(), |b| {
                        b.child(
                            Button::new("wt-mth-inh")
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("rotate-ccw").size(px(12.)))
                                .tooltip("恢复继承")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.mutate_policy(w, cx, |global, pol, scope| {
                                        policy_layer_mut_from(global, pol, scope)
                                            .remove("sync.method");
                                    });
                                })),
                        )
                    })
            },
            true,
            cx,
        ));

        let naming_card = card(
            "任务分支与工作树命名",
            Some("支持占位符：{repo} {id} {round} {slug} {date}。"),
            None,
            cx,
        )
        .child(self.policy_field_row(
            page,
            "task.path",
            "任务工作树路径",
            "相对工作区根的安全路径。",
            false,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "task.branch",
            "任务分支名模板",
            "新建需求分支的命名格式。",
            false,
            false,
            cx,
        ))
        .child(card_row(
            "需求简述风格",
            "配置为「简短中文」时，手填英文也会拒绝并要求调用方重新生成简短中文概述。",
            {
                let vals = ["doc_slug", "zh_short", "ascii"];
                let cur_idx = match cur_slug_style {
                    Some(Override::Set(l)) => l
                        .first()
                        .and_then(|s| vals.iter().position(|&v| v == s.as_str())),
                    _ => None,
                };
                let owner = cx.weak_entity();
                let seg = shell::segmented_bar_opt(
                    "wt-slug-style-seg",
                    &["沿用简称", "简短中文", "英文短标"],
                    cur_idx,
                    move |ix, w, cx| {
                        let u = vals[ix].to_owned();
                        let _ = owner.update(cx, |v, cx| {
                            v.mutate_policy(w, cx, |global, pol, scope| {
                                policy_layer_mut_from(global, pol, scope).insert(
                                    "task.slug_style".into(),
                                    Override::Set(vec![u.clone()]),
                                );
                            });
                        });
                    },
                );
                h_flex()
                    .gap_1()
                    .child(seg)
                    .when(cur_slug_style.is_some(), |b| {
                        b.child(
                            Button::new("wt-slug-style-inh")
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("rotate-ccw").size(px(12.)))
                                .tooltip("恢复继承")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.mutate_policy(w, cx, |global, pol, scope| {
                                        policy_layer_mut_from(global, pol, scope)
                                            .remove("task.slug_style");
                                    });
                                })),
                        )
                    })
            },
            false,
            cx,
        ))
        .child(self.policy_number_row(
            page,
            "task.slug_max_chars",
            "简述最大字数",
            "限制工作树与分支名中 {slug} 的字数上限。",
            "字",
            4,
            32,
            1,
            &[(8, "8"), (10, "10"), (12, "12"), (16, "16"), (24, "24")],
            false,
            cx,
        ))
        .child({
            let branches = Self::branch_choices_for(page);
            self.policy_field_row_with_branches(
                page,
                "role.upstream",
                "上游基准分支",
                "开发主线分支短名（支持下拉选取本地分支或点击「修改」手填）。",
                false,
                false,
                &branches,
                cx,
            )
        })
        .child({
            let branches = Self::branch_choices_for(page);
            self.policy_field_row_with_branches(
                page,
                "role.template",
                "模板分支角色",
                "固定模板工作树跟踪的本地分支短名（支持下拉选取或手填）。",
                false,
                false,
                &branches,
                cx,
            )
        })
        .child(self.policy_field_row(
            page,
            "base.template",
            "模板派生来源",
            "默认为 upstream。",
            false,
            false,
            cx,
        ))
        .child(self.policy_list_row(
            page,
            "init.copy",
            "建树复制白名单",
            "建树时复制的相对路径列表（如 .env.local）。",
            &[],
            false,
            cx,
        ))
        .child(self.policy_list_row(
            page,
            "init.link",
            "建树软链白名单",
            "建树时软链的相对路径列表（如 node_modules）。",
            &[],
            false,
            cx,
        ))
        .child(self.policy_list_row(
            page,
            "installer",
            "依赖安装命令",
            "程序与参数逐项录入（如 pnpm、install）。",
            &[],
            false,
            cx,
        ))
        .child(self.policy_list_row(
            page,
            "init.command",
            "建树初始化命令",
            "建树完成后可选执行的初始化命令与参数。",
            &[],
            true,
            cx,
        ));

        let custom_roles: Vec<(String, String)> = layer
            .map(|l| {
                l.iter()
                    .filter(|(k, _)| {
                        (k.starts_with("role.") || k.starts_with("base."))
                            && !matches!(
                                k.as_str(),
                                "role.upstream" | "role.template" | "base.template"
                            )
                    })
                    .map(|(k, v)| (k.clone(), Self::format_override_preview(Some(v))))
                    .collect()
            })
            .unwrap_or_default();
        let mut custom_roles_card = card(
            "自定义分支角色与派生基线（role.* / base.*）",
            Some("扩展除 upstream / template 之外的分支角色与派生来源。"),
            None,
            cx,
        );
        for (i, (k, val)) in custom_roles.iter().enumerate() {
            let rm_k = k.clone();
            custom_roles_card = custom_roles_card.child(card_row(
                k.clone(),
                val.clone(),
                Button::new(("rm-role-base", i))
                    .xsmall()
                    .ghost()
                    .icon(shell::icon("trash").size(px(12.)))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        let k = rm_k.clone();
                        v.mutate_policy(w, cx, |global, pol, scope| {
                            policy_layer_mut_from(global, pol, scope).remove(&k);
                        });
                    })),
                false,
                cx,
            ));
        }
        custom_roles_card = custom_roles_card.child(
            h_flex()
                .px_4()
                .py_3()
                .gap_2()
                .child(
                    div()
                        .w(px(210.))
                        .child(Input::new(&page.inputs.role_base_key).small()),
                )
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(&page.inputs.role_base_val).small()),
                )
                .child(
                    Button::new("add-role-base")
                        .small()
                        .outline()
                        .label("+ 添加")
                        .on_click(cx.listener(|v, _, w, cx| {
                            let Some(s) = &v.settings else { return };
                            let k = s.inputs.role_base_key.read(cx).value().trim().to_owned();
                            let val = s.inputs.role_base_val.read(cx).value().trim().to_owned();
                            if !(k.starts_with("role.") || k.starts_with("base.")) || val.is_empty()
                            {
                                if let Some(s) = &mut v.settings {
                                    s.notice = Some((
                                        "键名须以 role. 或 base. 开头且取值非空。".into(),
                                        true,
                                    ));
                                    cx.notify();
                                }
                                return;
                            }
                            v.mutate_policy(w, cx, |global, pol, scope| {
                                policy_layer_mut_from(global, pol, scope)
                                    .insert(k, Override::Set(vec![val]));
                            });
                            if let Some(s) = &mut v.settings {
                                s.inputs
                                    .role_base_key
                                    .update(cx, |i, cx| i.set_value("", w, cx));
                                s.inputs
                                    .role_base_val
                                    .update(cx, |i, cx| i.set_value("", w, cx));
                            }
                        })),
                ),
        );

        let gen_card = card(
            "构建生成文件防噪（git.generated_files）",
            Some("构建/命令后自动还原「执行前干净、执行后新变脏」的匹配文件，不改 .gitignore、不用 skip-worktree。"),
            Some(
                Button::new("add-gen-preset-uniapp")
                    .xsmall()
                    .outline()
                    .label("+ 常用生成文件预设")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.mutate_policy(w, cx, |global, pol, scope| {
                            let layer = policy_layer_mut_from(global, pol, scope);
                            let mut cur = match layer.get("git.generated_files") {
                                Some(Override::Set(l)) => l.clone(),
                                _ => Vec::new(),
                            };
                            for preset in [
                                "src/auto-imports.d.ts",
                                "src/components.d.ts",
                                "src/manifest.json",
                            ] {
                                if !cur.iter().any(|x| x == preset) {
                                    cur.push(preset.to_owned());
                                }
                            }
                            layer.insert("git.generated_files".into(), Override::Set(cur));
                        });
                    }))
                    .into_any_element(),
            ),
            cx,
        )
        .child(self.policy_list_row(
            page,
            "git.generated_files",
            "生成文件匹配列表",
            "相对路径或 glob 模式（禁止绝对路径或 ..）。",
            &[],
            true,
            cx,
        ));

        v_flex()
            .flex_1()
            .min_h_0()
            .child(scroll_column(
                "settings-wt-scroll",
                vec![
                    self.scope_bar(page, cx).into_any_element(),
                    preset_card.into_any_element(),
                    gen_card.into_any_element(),
                    naming_card.into_any_element(),
                    custom_roles_card.into_any_element(),
                ],
                cx,
            ))
            .child(self.policy_footer(page, cx))
    }

    /// 独立「文档与知识库」设置页：管理 `document-settings.json`、目录布局、脚本扩展名与 SQLite FTS5 索引维护。
    pub(super) fn settings_documents(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        let doc_card = card(
            "文档库位置与命名",
            Some("自定义目录结构与需求编号前缀；自定义根路径须在首次初始化前设置。"),
            None,
            cx,
        )
        .child(card_row(
            "文档根路径",
            "留空默认 <工作区>/.gitspace-vault；存在 knowledge/ 时自动关联。",
            h_flex()
                .gap_1p5()
                .items_center()
                .child(
                    div()
                        .w(px(230.))
                        .child(Input::new(&page.inputs.doc_root).small()),
                )
                .child(
                    Button::new("pick-existing-vault")
                        .xsmall()
                        .outline()
                        .icon(shell::icon("folder-open").size(px(12.)))
                        .label("选择已有目录…")
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.pick_existing_vault(w, cx);
                        })),
                ),
            false,
            cx,
        ))
        .child(card_row(
            "需求子目录",
            "存放需求主文档。",
            div()
                .w(px(190.))
                .child(Input::new(&page.inputs.doc_req).small()),
            false,
            cx,
        ))
        .child(card_row(
            "知识子目录",
            "存放沉淀知识库。",
            div()
                .w(px(190.))
                .child(Input::new(&page.inputs.doc_know).small()),
            false,
            cx,
        ))
        .child(card_row(
            "需求主文件名",
            "须以 .md 结尾。",
            div()
                .w(px(190.))
                .child(Input::new(&page.inputs.doc_primary).small()),
            false,
            cx,
        ))
        .child(card_row(
            "批注文件名",
            "须以 .md 结尾。",
            div()
                .w(px(190.))
                .child(Input::new(&page.inputs.doc_review).small()),
            false,
            cx,
        ))
        .child(card_row(
            "需求编号前缀",
            "如 REQ 生成 REQ-xxxxxxxx。",
            div()
                .w(px(190.))
                .child(Input::new(&page.inputs.doc_prefix).small()),
            false,
            cx,
        ))
        .child(card_row(
            "目录命名模板",
            "支持 {id} {slug} {year}，须含 {id}。",
            div()
                .w(px(230.))
                .child(Input::new(&page.inputs.doc_folder).small()),
            false,
            cx,
        ))
        .child(card_row(
            "归档子目录",
            "默认「归档」。",
            div()
                .w(px(190.))
                .child(Input::new(&page.inputs.doc_archive).small()),
            false,
            cx,
        ))
        .child(card_row(
            "按月份分目录",
            "开启后新建需求放入 <年份>/<月份>/<需求目录>。",
            Switch::new("sw-doc-month")
                .checked(page.docs.layout.group_by_month)
                .on_change(cx.listener(|v, on: &bool, w, cx| {
                    if let Some(page) = &mut v.settings {
                        Self::flush_doc_inputs_best_effort(page, cx);
                        page.docs.layout.group_by_month = *on;
                        Self::sync_editors_from_models(page, w, cx);
                    }
                    cx.notify();
                })),
            true,
            cx,
        ));

        let session_cfg = &page.docs.layout.session_docs;
        let mut session_card = card(
            "会话目录与编号文档",
            Some("将每个需求/会话收敛为目录，有价值文档与脚本按数字编号前缀存放。"),
            None,
            cx,
        )
        .child(card_row(
            "启用数字编号约定",
            "通过新建菜单或 MCP 新增会话文档时自动递增编号前缀。",
            Switch::new("sw-session-enabled")
                .checked(session_cfg.enabled)
                .on_change(cx.listener(|v, on: &bool, w, cx| {
                    if let Some(page) = &mut v.settings {
                        Self::flush_doc_inputs_best_effort(page, cx);
                        page.docs.layout.session_docs.enabled = *on;
                        Self::sync_editors_from_models(page, w, cx);
                    }
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "始终显示需求目录",
            "开启后即使只有单篇主记录也保留目录节点，便于一键加子文档。",
            Switch::new("sw-session-always-dir")
                .checked(session_cfg.always_show_folder)
                .on_change(cx.listener(|v, on: &bool, w, cx| {
                    if let Some(page) = &mut v.settings {
                        Self::flush_doc_inputs_best_effort(page, cx);
                        page.docs.layout.session_docs.always_show_folder = *on;
                        Self::sync_editors_from_models(page, w, cx);
                    }
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "编号格式",
            "零填充位数（1–4）、起始序号（0–100）及分隔符（如 01-）。",
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    v_flex()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(crate::themes::type_scale(cx).micro)
                                .text_color(cx.theme().muted_foreground)
                                .child("位数"),
                        )
                        .child(
                            div()
                                .w(px(64.))
                                .child(Input::new(&page.inputs.doc_session_width).small()),
                        ),
                )
                .child(
                    v_flex()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(crate::themes::type_scale(cx).micro)
                                .text_color(cx.theme().muted_foreground)
                                .child("起始"),
                        )
                        .child(
                            div()
                                .w(px(64.))
                                .child(Input::new(&page.inputs.doc_session_start).small()),
                        ),
                )
                .child(
                    v_flex()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(crate::themes::type_scale(cx).micro)
                                .text_color(cx.theme().muted_foreground)
                                .child("分隔符"),
                        )
                        .child(
                            div()
                                .w(px(64.))
                                .child(Input::new(&page.inputs.doc_session_sep).small()),
                        ),
                ),
            false,
            cx,
        ));
        for (idx, slot) in session_cfg.slots.iter().enumerate() {
            let auto_on = slot.auto_create;
            let seq_desc = slot.seq.map(|n| format!(" · 序号 {n}")).unwrap_or_default();
            let desc = format!(
                "{} · .{}{} · {}",
                slot.key,
                slot.extension,
                seq_desc,
                if auto_on {
                    "新建需求时自动创建"
                } else {
                    "按需创建"
                }
            );
            session_card = session_card.child(card_row(
                slot.name.clone(),
                desc,
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Switch::new(("sw-slot-auto", idx))
                            .checked(auto_on)
                            .on_change(cx.listener(move |v, on: &bool, w, cx| {
                                if let Some(page) = &mut v.settings {
                                    Self::flush_doc_inputs_best_effort(page, cx);
                                    if let Some(s) =
                                        page.docs.layout.session_docs.slots.get_mut(idx)
                                    {
                                        s.auto_create = *on;
                                    }
                                    Self::sync_editors_from_models(page, w, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("edit-doc-slot", idx))
                            .xsmall()
                            .ghost()
                            .label("编辑")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_doc_slot_edit_dialog(idx, w, cx);
                            })),
                    )
                    .child(
                        Button::new(("del-doc-slot", idx))
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("trash").size(px(12.)))
                            .tooltip("移除预设槽位")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                if let Some(page) = &mut v.settings {
                                    Self::flush_doc_inputs_best_effort(page, cx);
                                    if idx < page.docs.layout.session_docs.slots.len() {
                                        page.docs.layout.session_docs.slots.remove(idx);
                                    }
                                    Self::sync_editors_from_models(page, w, cx);
                                }
                                cx.notify();
                            })),
                    ),
                false,
                cx,
            ));
        }
        session_card = session_card.child(card_row(
            "添加预设槽位",
            "如「调研分析 / md」或「存量清理 / sql」。",
            h_flex()
                .gap_1p5()
                .items_center()
                .child(
                    div()
                        .w(px(160.))
                        .child(Input::new(&page.inputs.doc_slot_name).small()),
                )
                .child(
                    div()
                        .w(px(76.))
                        .child(Input::new(&page.inputs.doc_slot_ext).small()),
                )
                .child(
                    Button::new("add-doc-slot")
                        .xsmall()
                        .outline()
                        .icon(shell::icon("plus").size(px(12.)))
                        .label("添加")
                        .on_click(cx.listener(|v, _, w, cx| {
                            if let Some(page) = &mut v.settings {
                                let name =
                                    page.inputs.doc_slot_name.read(cx).value().trim().to_owned();
                                let ext_raw = page
                                    .inputs
                                    .doc_slot_ext
                                    .read(cx)
                                    .value()
                                    .trim()
                                    .trim_start_matches('.')
                                    .to_ascii_lowercase();
                                let ext = if ext_raw.is_empty() {
                                    "md".to_owned()
                                } else {
                                    ext_raw
                                };
                                if name.is_empty() {
                                    page.notice = Some(("槽位名称不能为空。".into(), true));
                                } else {
                                    let mut idx = page.docs.layout.session_docs.slots.len() + 1;
                                    let mut key = format!("slot_{idx}");
                                    while page
                                        .docs
                                        .layout
                                        .session_docs
                                        .slots
                                        .iter()
                                        .any(|s| s.key == key)
                                    {
                                        idx += 1;
                                        key = format!("slot_{idx}");
                                    }
                                    page.docs.layout.session_docs.slots.push(SessionDocSlot {
                                        key,
                                        name,
                                        extension: ext,
                                        seq: None,
                                        auto_create: false,
                                        template: String::new(),
                                    });
                                    page.inputs
                                        .doc_slot_name
                                        .update(cx, |s, cx| s.set_value("", w, cx));
                                    page.inputs
                                        .doc_slot_ext
                                        .update(cx, |s, cx| s.set_value("", w, cx));
                                    Self::sync_editors_from_models(page, w, cx);
                                    page.notice = None;
                                }
                            }
                            cx.notify();
                        })),
                ),
            true,
            cx,
        ));

        let mut dirs_card = card(
            "目录显示、隐藏与额外目录",
            Some("灵活控制项目文档、默认隐藏与完全排除目录，以及额外挂载的文档/脚本目录。"),
            Some(
                Button::new("pick-extra-doc-dir")
                    .xsmall()
                    .outline()
                    .icon(shell::icon("folder-plus").size(px(12.)))
                    .label("选择目录加入…")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.pick_extra_doc_dir(w, cx);
                    }))
                    .into_any_element(),
            ),
            cx,
        )
        .child(card_row(
            "显示项目文档",
            "自动扫描工作区根与配置的 docs 等目录（只读）。",
            Switch::new("sw-show-project-docs")
                .checked(page.docs.layout.show_project_docs)
                .on_change(cx.listener(|v, on: &bool, w, cx| {
                    if let Some(page) = &mut v.settings {
                        Self::flush_doc_inputs_best_effort(page, cx);
                        page.docs.layout.show_project_docs = *on;
                        Self::sync_editors_from_models(page, w, cx);
                    }
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "项目只读目录",
            "逗号分隔相对工作区根的目录名。",
            div()
                .w(px(230.))
                .child(Input::new(&page.inputs.doc_project_dirs).small()),
            false,
            cx,
        ))
        .child(card_row(
            "启用默认构建/产物目录排除",
            format!("内置默认跳过：{}", DEFAULT_EXCLUDE_DIRS.join(", ")),
            Switch::new("sw-doc-default-excl")
                .checked(page.docs.layout.use_default_excludes)
                .on_change(cx.listener(|v, on: &bool, w, cx| {
                    if let Some(page) = &mut v.settings {
                        Self::flush_doc_inputs_best_effort(page, cx);
                        page.docs.layout.use_default_excludes = *on;
                        Self::sync_editors_from_models(page, w, cx);
                    }
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "完全排除目录",
            "不扫描、不建索引，支持逗号分隔相对路径。",
            div()
                .w(px(230.))
                .child(Input::new(&page.inputs.doc_exclude_dirs).small()),
            false,
            cx,
        ))
        .child(card_row(
            "默认隐藏目录",
            "仍参与索引与搜索，可在文档侧栏点击「眼睛」临时显示。",
            div()
                .w(px(230.))
                .child(Input::new(&page.inputs.doc_hidden_dirs).small()),
            false,
            cx,
        ));
        for (idx, extra) in page.docs.layout.extra_dirs.iter().enumerate() {
            let desc = format!(
                "{} · {} · {}",
                extra.id,
                extra.path,
                if extra.writable {
                    "可编辑"
                } else {
                    "只读"
                }
            );
            dirs_card = dirs_card.child(card_row(
                extra.label.clone(),
                desc,
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("显示"),
                    )
                    .child(
                        Switch::new(("sw-extra-vis", idx))
                            .checked(extra.visible)
                            .on_change(cx.listener(move |v, on: &bool, w, cx| {
                                if let Some(page) = &mut v.settings
                                    && let Some(e) = page.docs.layout.extra_dirs.get_mut(idx)
                                {
                                    e.visible = *on;
                                    Self::sync_editors_from_models(page, w, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("可写"),
                    )
                    .child(
                        Switch::new(("sw-extra-rw", idx))
                            .checked(extra.writable)
                            .on_change(cx.listener(move |v, on: &bool, w, cx| {
                                if let Some(page) = &mut v.settings
                                    && let Some(e) = page.docs.layout.extra_dirs.get_mut(idx)
                                {
                                    e.writable = *on;
                                    Self::sync_editors_from_models(page, w, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("edit-extra-dir", idx))
                            .xsmall()
                            .ghost()
                            .label("编辑")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_extra_doc_dir_edit_dialog(idx, w, cx);
                            })),
                    )
                    .child(
                        Button::new(("del-extra-dir", idx))
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("trash").size(px(12.)))
                            .tooltip("移除额外目录")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                if let Some(page) = &mut v.settings {
                                    Self::flush_doc_inputs_best_effort(page, cx);
                                    if idx < page.docs.layout.extra_dirs.len() {
                                        page.docs.layout.extra_dirs.remove(idx);
                                    }
                                    Self::sync_editors_from_models(page, w, cx);
                                }
                                cx.notify();
                            })),
                    ),
                false,
                cx,
            ));
        }
        dirs_card = dirs_card.child(card_row(
            "手动加入额外目录",
            "填写显示名与路径（支持相对工作区根或绝对路径）。",
            h_flex()
                .gap_1p5()
                .items_center()
                .child(
                    div()
                        .w(px(110.))
                        .child(Input::new(&page.inputs.doc_extra_label).small()),
                )
                .child(
                    div()
                        .w(px(190.))
                        .child(Input::new(&page.inputs.doc_extra_path).small()),
                )
                .child(
                    Button::new("add-extra-dir")
                        .xsmall()
                        .outline()
                        .icon(shell::icon("plus").size(px(12.)))
                        .label("添加")
                        .on_click(cx.listener(|v, _, w, cx| {
                            if let Some(page) = &mut v.settings {
                                let label = page
                                    .inputs
                                    .doc_extra_label
                                    .read(cx)
                                    .value()
                                    .trim()
                                    .to_owned();
                                let path = page
                                    .inputs
                                    .doc_extra_path
                                    .read(cx)
                                    .value()
                                    .trim()
                                    .to_owned();
                                if path.is_empty() {
                                    page.notice = Some(("额外目录路径不能为空。".into(), true));
                                } else {
                                    let mut idx = page.docs.layout.extra_dirs.len() + 1;
                                    let mut slug_id = format!("dir_{idx}");
                                    while page
                                        .docs
                                        .layout
                                        .extra_dirs
                                        .iter()
                                        .any(|e| e.id == slug_id)
                                    {
                                        idx += 1;
                                        slug_id = format!("dir_{idx}");
                                    }
                                    let display_label = if label.is_empty() {
                                        Path::new(&path)
                                            .file_name()
                                            .and_then(|s| s.to_str())
                                            .unwrap_or("额外目录")
                                            .to_owned()
                                    } else {
                                        label
                                    };
                                    page.docs.layout.extra_dirs.push(ExtraDocDir {
                                        id: slug_id,
                                        label: display_label,
                                        path,
                                        writable: false,
                                        visible: true,
                                        extensions: Vec::new(),
                                    });
                                    page.inputs
                                        .doc_extra_label
                                        .update(cx, |s, cx| s.set_value("", w, cx));
                                    page.inputs
                                        .doc_extra_path
                                        .update(cx, |s, cx| s.set_value("", w, cx));
                                    Self::sync_editors_from_models(page, w, cx);
                                    page.notice = None;
                                }
                            }
                            cx.notify();
                        })),
                ),
            true,
            cx,
        ));

        let active_script_exts: Vec<String> = page.docs.layout.effective_script_extensions();
        let mut ext_chips = h_flex().gap_1p5().flex_wrap();
        for &ext in DEFAULT_SCRIPT_EXTENSIONS
            .iter()
            .chain(EXTRA_SCRIPT_EXTENSION_PRESETS.iter())
        {
            let on = active_script_exts.iter().any(|e| e == ext);
            let ext_owned = ext.to_owned();
            let mut btn = Button::new(SharedString::from(format!("doc-ext-{ext}")))
                .xsmall()
                .label(format!(".{ext}"));
            btn = if on { btn.primary() } else { btn.outline() };
            ext_chips = ext_chips.child(btn.on_click(cx.listener(move |v, _, w, cx| {
                if let Some(page) = &mut v.settings {
                    Self::flush_doc_inputs_best_effort(page, cx);
                    let mut list = page.docs.layout.effective_script_extensions();
                    if let Some(pos) = list.iter().position(|x| x == &ext_owned) {
                        list.remove(pos);
                    } else {
                        list.push(ext_owned.clone());
                    }
                    page.docs.layout.script_extensions = list.clone();
                    page.inputs
                        .doc_script_exts
                        .update(cx, |s, cx| s.set_value(list.join(", "), w, cx));
                    Self::sync_editors_from_models(page, w, cx);
                }
                cx.notify();
            })));
        }
        let script_hint = format!(
            "默认启用 {}；点击下方芯片快速开关扩展格式（json/js/ts/xml/txt 等）。",
            DEFAULT_SCRIPT_EXTENSIONS.join(", ")
        );
        let script_card = card(
            "脚本文档支持",
            Some("将 SQL、Shell、Python 与配置文本作为文档索引、高亮预览并支持双链关联。"),
            None,
            cx,
        )
        .child(card_row(
            "启用脚本文档",
            "关闭后仅索引和展示 Markdown 文档。",
            Switch::new("sw-script-docs")
                .checked(page.docs.layout.enable_script_docs)
                .on_change(cx.listener(|v, on: &bool, w, cx| {
                    if let Some(page) = &mut v.settings {
                        Self::flush_doc_inputs_best_effort(page, cx);
                        page.docs.layout.enable_script_docs = *on;
                        Self::sync_editors_from_models(page, w, cx);
                    }
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(div().px_4().py_2p5().child(ext_chips))
        .child(card_row(
            "允许的扩展名",
            script_hint,
            div()
                .w(px(260.))
                .child(Input::new(&page.inputs.doc_script_exts).small()),
            true,
            cx,
        ));

        let shelf_opt = self
            .desk
            .as_ref()
            .map(|d| d.opened.shelf.as_ref())
            .or_else(|| {
                let ws_key = self.workspace_key()?;
                self.cached_shelf
                    .as_ref()
                    .filter(|(k, _)| *k == ws_key)
                    .map(|(_, s)| s.as_ref())
            });
        let skip_info = shelf_opt
            .filter(|s| s.skipped_count > 0 || s.truncated)
            .map(|s| {
                let samples = s
                    .skipped_samples
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("、");
                let mut detail =
                    format!("本次扫描跳过 {} 个不支持/过大/硬链接文件", s.skipped_count);
                if s.truncated {
                    detail.push_str("，且已触达文件扫描上限");
                }
                if !samples.is_empty() {
                    detail.push_str(&format!("（示例：{samples}）"));
                }
                let badge_text = if s.truncated {
                    "扫描已达上限".to_owned()
                } else {
                    format!("跳过 {}", s.skipped_count)
                };
                let tone = if s.truncated {
                    shell::Tone::Warning
                } else {
                    shell::Tone::Neutral
                };
                (detail, badge_text, tone)
            });

        let index_card = if let Some(desk_stats) = page.doc_index_stats.as_ref() {
            let size_label = if desk_stats.bytes > 0 && desk_stats.bytes < 1024 {
                "<1 KB".to_owned()
            } else {
                format!("{} KB", desk_stats.bytes / 1024)
            };
            let rebuild_btn = self.desk.is_some().then(|| {
                Button::new("settings-rebuild-doc-idx")
                    .xsmall()
                    .outline()
                    .icon(shell::icon("refresh-ccw").size(px(12.)))
                    .label("重建索引")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.refresh_documents(true, true, w, cx);
                    }))
                    .into_any_element()
            });
            let subtitle = if self.desk.is_some() {
                "SQLite FTS5 v2 全文与章节切片索引状态，可按需触发强制全量重建。"
            } else {
                "SQLite FTS5 v2 索引统计；打开「文档」视图后可触发强制全量重建。"
            };
            let mut c =
                card("本地索引与健康维护", Some(subtitle), rebuild_btn, cx).child(card_row(
                    "索引版本 / 文档数",
                    format!(
                        "Schema v{} · {} 篇文档 · {} 个章节切片 · {} 条引用边",
                        desk_stats.schema_version,
                        desk_stats.doc_count,
                        desk_stats.section_count,
                        desk_stats.edge_count
                    ),
                    shell::badge(size_label, shell::Tone::Neutral, cx),
                    skip_info.is_none(),
                    cx,
                ));
            if let Some((detail, badge_text, tone)) = skip_info {
                c = c.child(card_row(
                    "跳过 / 扫描上限",
                    detail,
                    shell::badge(badge_text, tone, cx),
                    true,
                    cx,
                ));
            }
            c
        } else {
            let mut c = card(
                "本地索引与健康维护",
                Some("打开「文档」视图初始化后可查看 SQLite FTS5 v2 索引统计并一键重建。"),
                None,
                cx,
            );
            if let Some((detail, badge_text, tone)) = skip_info {
                c = c.child(card_row(
                    "跳过 / 扫描上限",
                    detail,
                    shell::badge(badge_text, tone, cx),
                    true,
                    cx,
                ));
            }
            c
        };

        let templates_card = card(
            "文档正文模板",
            Some("新建需求主文档或知识条目时使用的 Markdown 初始模板（留空使用内置默认）。"),
            None,
            cx,
        )
        .child(
            v_flex()
                .px_4()
                .py_3()
                .gap_2()
                .border_b_1()
                .border_color(cx.theme().border.opacity(0.45))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .child("需求正文模板（requirement_template）"),
                )
                .child(Textarea::new(&page.inputs.doc_req_tpl).h(px(96.))),
        )
        .child(
            v_flex()
                .px_4()
                .py_3()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .child("知识正文模板（knowledge_template）"),
                )
                .child(Textarea::new(&page.inputs.doc_know_tpl).h(px(96.))),
        );

        let dp = self.app_prefs.documents.clone();
        let wp = self.app_prefs.work.clone();
        let desk_prefs_card = card(
            "阅读、自动保存与工作台默认",
            Some("全局默认值（app-prefs.json），即时作用于新建工作区与文档编辑自动暂存。"),
            None,
            cx,
        )
        .child(card_row(
            "默认文档视图模式",
            "新建工作区打开文档时的初始模式。",
            {
                let vals = ["reading", "split", "source"];
                let sel = vals
                    .iter()
                    .position(|v| *v == dp.default_view_mode.as_str())
                    .unwrap_or(0);
                let owner = cx.weak_entity();
                shell::segmented_bar(
                    "doc-def-view-seg",
                    &["阅读", "分屏", "源码"],
                    sel,
                    move |ix, _, cx| {
                        let mode = vals[ix].to_owned();
                        let _ = owner.update(cx, |v, cx| {
                            let mut next = v.app_prefs.clone();
                            next.documents.default_view_mode = mode;
                            v.save_app_prefs(next, cx);
                            cx.notify();
                        });
                    },
                )
            },
            false,
            cx,
        ))
        .child(card_row(
            "默认文档分组",
            "文档侧栏树默认按语义、物理目录或平铺展示。",
            {
                let vals = ["semantic", "physical", "flat"];
                let sel = vals
                    .iter()
                    .position(|v| *v == dp.default_grouping.as_str())
                    .unwrap_or(0);
                let owner = cx.weak_entity();
                shell::segmented_bar(
                    "doc-def-grp-seg",
                    &["语义", "物理目录", "平铺"],
                    sel,
                    move |ix, _, cx| {
                        let grp = vals[ix].to_owned();
                        let _ = owner.update(cx, |v, cx| {
                            let mut next = v.app_prefs.clone();
                            next.documents.default_grouping = grp;
                            v.save_app_prefs(next, cx);
                            cx.notify();
                        });
                    },
                )
            },
            false,
            cx,
        ))
        .child(card_row(
            "默认右侧抽屉页签",
            "打开文档页时右侧检查面板默认激活页签。",
            {
                let vals = ["outline", "properties", "links", "health"];
                let sel = vals
                    .iter()
                    .position(|v| *v == dp.default_right_tab.as_str())
                    .unwrap_or(0);
                let owner = cx.weak_entity();
                shell::segmented_bar(
                    "doc-def-tab-seg",
                    &["大纲", "属性", "关联", "体检"],
                    sel,
                    move |ix, _, cx| {
                        let tab = vals[ix].to_owned();
                        let _ = owner.update(cx, |v, cx| {
                            let mut next = v.app_prefs.clone();
                            next.documents.default_right_tab = tab;
                            v.save_app_prefs(next, cx);
                            cx.notify();
                        });
                    },
                )
            },
            false,
            cx,
        ))
        .child(card_row(
            "编辑草稿自动暂存",
            "空闲防抖后自动保存编辑中草稿，减少切换视图丢稿风险。",
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    Switch::new("sw-doc-autosave")
                        .checked(dp.autosave_enabled)
                        .on_change(cx.listener(|v, on: &bool, _, cx| {
                            let mut next = v.app_prefs.clone();
                            next.documents.autosave_enabled = *on;
                            v.save_app_prefs(next, cx);
                            if let Some(d) = &mut v.desk {
                                d.autosave_enabled = *on;
                            }
                            cx.notify();
                        })),
                )
                .child({
                    let vals = [1u8, 2, 5, 10];
                    let sel = vals.iter().position(|&s| s == dp.autosave_delay_secs);
                    let owner = cx.weak_entity();
                    shell::segmented_bar_opt(
                        "doc-autosave-delay-seg",
                        &["1s", "2s", "5s", "10s"],
                        sel,
                        move |ix, _, cx| {
                            let secs = vals[ix];
                            let _ = owner.update(cx, |v, cx| {
                                let mut next = v.app_prefs.clone();
                                next.documents.autosave_delay_secs = secs;
                                v.save_app_prefs(next, cx);
                                if let Some(d) = &mut v.desk {
                                    d.autosave_delay_secs = secs;
                                }
                                cx.notify();
                            });
                        },
                    )
                }),
            false,
            cx,
        ))
        .child(card_row(
            "需求工作台默认视图",
            "新建工作区打开「需求」时默认呈现方式。",
            {
                let vals = ["workbench", "board"];
                let sel = usize::from(wp.default_view_mode == "board");
                let owner = cx.weak_entity();
                shell::segmented_bar(
                    "work-def-view-seg",
                    &["工作台", "看板"],
                    sel,
                    move |ix, _, cx| {
                        let mode = vals[ix].to_owned();
                        let _ = owner.update(cx, |v, cx| {
                            let mut next = v.app_prefs.clone();
                            next.work.default_view_mode = mode;
                            v.save_app_prefs(next, cx);
                            cx.notify();
                        });
                    },
                )
            },
            false,
            cx,
        ))
        .child(card_row(
            "需求列表默认分组",
            "新建工作区「需求」侧栏列表默认分组方式。",
            {
                let vals = ["directory_tree", "status", "repository", "flat"];
                let sel = vals
                    .iter()
                    .position(|v| *v == wp.default_group_by.as_str())
                    .unwrap_or(0);
                let owner = cx.weak_entity();
                shell::segmented_bar(
                    "work-def-grp-seg",
                    &["目录树", "状态", "仓库", "平铺"],
                    sel,
                    move |ix, _, cx| {
                        let grp = vals[ix].to_owned();
                        let _ = owner.update(cx, |v, cx| {
                            let mut next = v.app_prefs.clone();
                            next.work.default_group_by = grp;
                            v.save_app_prefs(next, cx);
                            cx.notify();
                        });
                    },
                )
            },
            true,
            cx,
        ));

        v_flex()
            .flex_1()
            .min_h_0()
            .child(scroll_column(
                "settings-doc-scroll",
                vec![
                    doc_card.into_any_element(),
                    session_card.into_any_element(),
                    dirs_card.into_any_element(),
                    script_card.into_any_element(),
                    templates_card.into_any_element(),
                    desk_prefs_card.into_any_element(),
                    index_card.into_any_element(),
                ],
                cx,
            ))
            .child(
                h_flex()
                    .w_full()
                    .px_5()
                    .py_2p5()
                    .justify_end()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().background)
                    .child(
                        Button::new("save-doc-settings")
                            .small()
                            .primary()
                            .label("保存文档库设置")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.save_config_file("documents", false, w, cx);
                            })),
                    ),
            )
    }

    /// 原地编辑会话文档预设槽位（名称、扩展名、序号、自动创建与正文模板）。
    fn open_doc_slot_edit_dialog(&mut self, idx: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(slot) = self
            .settings
            .as_ref()
            .and_then(|s| s.docs.layout.session_docs.slots.get(idx))
            .cloned()
        else {
            return;
        };
        let name_in = cx.new(|cx| InputState::new(w, cx).default_value(slot.name.clone()));
        let ext_in = cx.new(|cx| InputState::new(w, cx).default_value(slot.extension.clone()));
        let seq_in = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("可选整数序号")
                .default_value(slot.seq.map(|n| n.to_string()).unwrap_or_default())
        });
        let tpl_in = cx.new(|cx| {
            TextareaState::new(w, cx)
                .rows(4)
                .placeholder("可选初始正文模板")
                .default_value(slot.template.clone())
        });
        let auto_state = cx.new(|_| slot.auto_create);
        let owner = cx.weak_entity();
        w.open_dialog(cx, move |dialog, _, cx| {
            let auto_on = *auto_state.read(cx);
            let a_cb = auto_state.clone();
            let (n_ok, e_ok, s_ok, t_ok, a_ok) = (
                name_in.clone(),
                ext_in.clone(),
                seq_in.clone(),
                tpl_in.clone(),
                auto_state.clone(),
            );
            let o_ok = owner.clone();
            dialog
                .w(px(520.))
                .title(format!("编辑文档槽位 · {}", slot.name))
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(div().flex_1().child(Input::new(&name_in).small()))
                                .child(div().w(px(80.)).child(Input::new(&ext_in).small()))
                                .child(div().w(px(100.)).child(Input::new(&seq_in).small())),
                        )
                        .child(
                            Checkbox::new("slot-edit-auto")
                                .small()
                                .checked(auto_on)
                                .label("新建需求时自动创建")
                                .on_change(move |on: &bool, _, cx| {
                                    a_cb.update(cx, |s, cx| {
                                        *s = *on;
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(Textarea::new(&tpl_in).h(px(100.))),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("slot-edit-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("slot-edit-save")
                                .small()
                                .primary()
                                .label("保存")
                                .on_click(move |_, w, cx| {
                                    let name = n_ok.read(cx).value().trim().to_owned();
                                    let ext = e_ok
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .trim_start_matches('.')
                                        .to_ascii_lowercase();
                                    let seq = s_ok.read(cx).value().trim().parse::<u16>().ok();
                                    let template = t_ok.read(cx).value().to_string();
                                    let auto_create = *a_ok.read(cx);
                                    if name.is_empty() {
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let _ = o_ok.update(cx, |v, cx| {
                                        if let Some(page) = &mut v.settings {
                                            Self::flush_doc_inputs_best_effort(page, cx);
                                            if let Some(item) =
                                                page.docs.layout.session_docs.slots.get_mut(idx)
                                            {
                                                item.name = name;
                                                item.extension =
                                                    if ext.is_empty() { "md".into() } else { ext };
                                                item.seq = seq;
                                                item.auto_create = auto_create;
                                                item.template = template;
                                            }
                                            Self::sync_editors_from_models(page, w, cx);
                                            cx.notify();
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    /// 原地编辑额外文档挂载目录（显示名、路径、扩展名过滤、显隐与可写开关）。
    fn open_extra_doc_dir_edit_dialog(
        &mut self,
        idx: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(extra) = self
            .settings
            .as_ref()
            .and_then(|s| s.docs.layout.extra_dirs.get(idx))
            .cloned()
        else {
            return;
        };
        let label_in = cx.new(|cx| InputState::new(w, cx).default_value(extra.label.clone()));
        let path_in = cx.new(|cx| InputState::new(w, cx).default_value(extra.path.clone()));
        let exts_in = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("留空不限，或逗号分隔如 md, sql")
                .default_value(extra.extensions.join(", "))
        });
        let vis_state = cx.new(|_| extra.visible);
        let rw_state = cx.new(|_| extra.writable);
        let owner = cx.weak_entity();
        w.open_dialog(cx, move |dialog, _, cx| {
            let vis = *vis_state.read(cx);
            let rw = *rw_state.read(cx);
            let v_cb = vis_state.clone();
            let r_cb = rw_state.clone();
            let (l_ok, p_ok, e_ok, v_ok, r_ok) = (
                label_in.clone(),
                path_in.clone(),
                exts_in.clone(),
                vis_state.clone(),
                rw_state.clone(),
            );
            let o_ok = owner.clone();
            dialog
                .w(px(520.))
                .title(format!("编辑额外目录 · {}", extra.label))
                .child(
                    v_flex()
                        .gap_2()
                        .child(Input::new(&label_in).small())
                        .child(Input::new(&path_in).small())
                        .child(Input::new(&exts_in).small())
                        .child(
                            h_flex()
                                .gap_4()
                                .child(
                                    Checkbox::new("extra-edit-vis")
                                        .small()
                                        .checked(vis)
                                        .label("侧栏显示")
                                        .on_change(move |on: &bool, _, cx| {
                                            v_cb.update(cx, |s, cx| {
                                                *s = *on;
                                                cx.notify();
                                            });
                                        }),
                                )
                                .child(
                                    Checkbox::new("extra-edit-rw")
                                        .small()
                                        .checked(rw)
                                        .label("允许编辑写入")
                                        .on_change(move |on: &bool, _, cx| {
                                            r_cb.update(cx, |s, cx| {
                                                *s = *on;
                                                cx.notify();
                                            });
                                        }),
                                ),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("extra-edit-cancel")
                                .small()
                                .ghost()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("extra-edit-save")
                                .small()
                                .primary()
                                .label("保存")
                                .on_click(move |_, w, cx| {
                                    let label = l_ok.read(cx).value().trim().to_owned();
                                    let path = p_ok.read(cx).value().trim().to_owned();
                                    let extensions: Vec<String> = split_csv(&e_ok.read(cx).value())
                                        .into_iter()
                                        .map(|e| e.trim_start_matches('.').to_ascii_lowercase())
                                        .filter(|e| !e.is_empty())
                                        .collect();
                                    let visible = *v_ok.read(cx);
                                    let writable = *r_ok.read(cx);
                                    if path.is_empty() {
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let _ = o_ok.update(cx, |v, cx| {
                                        if let Some(page) = &mut v.settings {
                                            Self::flush_doc_inputs_best_effort(page, cx);
                                            if let Some(item) =
                                                page.docs.layout.extra_dirs.get_mut(idx)
                                            {
                                                if !label.is_empty() {
                                                    item.label = label;
                                                }
                                                item.path = path;
                                                item.extensions = extensions;
                                                item.visible = visible;
                                                item.writable = writable;
                                            }
                                            Self::sync_editors_from_models(page, w, cx);
                                            cx.notify();
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    /// 独立「工作流与交付」设置页：管理 `policy.json` 四级策略中的工作流与分轨交付规则。
    pub(super) fn settings_delivery(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        let (eff_wf_mode, eff_wf_src) = &page.effective_workflow_mode;
        let (eff_manual, eff_src) = &page.effective_manual_approval;
        let layer = policy_layer_from(&page.global_policy, &page.policy, &page.scope);
        let scope_wf_ov = layer.and_then(|l| l.get("workflow.mode"));
        let scope_wf_idx = match scope_wf_ov {
            None | Some(Override::Inherit) => Some(0),
            Some(Override::Set(l)) => match l.first().map(String::as_str) {
                Some("lite") => Some(1),
                Some("standard") => Some(2),
                Some("strict") => Some(3),
                _ => None,
            },
            _ => None,
        };
        let (wf_draft_differs, wf_draft_conflict) = match page
            .policy
            .effective_workflow_mode(Some(&page.global_policy))
        {
            Ok((d_mode, d_src)) => (
                (d_mode, d_src.as_str()) != (*eff_wf_mode, eff_wf_src.as_str()),
                None,
            ),
            Err(e) => (true, Some(e)),
        };
        let has_legacy_repo_wf = page
            .scope
            .repo()
            .and_then(|repo| page.policy.repositories.get(repo))
            .is_some_and(|l| l.contains_key("workflow.mode"));
        let owner_wf = cx.weak_entity();
        let workflow_mode_card = card(
            "默认需求工作流模式",
            Some("默认「轻量优先（lite）」：新需求默认创建为轻量跟踪，AI 或人工按工作量决定是否升级为受管研发；「标准/严格受管」默认走受管立项。修改后点击底部「保存并生效」或「保存全局默认」启用。"),
            None,
            cx,
        )
        .child(status_row(
            "当前工作区生效状态",
            "桌面端「新建需求」与独立 MCP 实时共用此生效值，无需重启应用。",
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_1p5()
                .items_center()
                .child(shell::badge(
                    format!("模式：{}（来源：{eff_wf_src}）", eff_wf_mode.label()),
                    match eff_wf_mode {
                        gitspace_domain::policy::WorkflowMode::Lite => shell::Tone::Success,
                        gitspace_domain::policy::WorkflowMode::Standard => shell::Tone::Primary,
                        gitspace_domain::policy::WorkflowMode::Strict => shell::Tone::Warning,
                    },
                    cx,
                ))
                .when(wf_draft_conflict.is_some(), |r| {
                    r.child(shell::badge("草稿存在冲突", shell::Tone::Danger, cx))
                })
                .when(wf_draft_conflict.is_none() && wf_draft_differs, |r| {
                    r.child(shell::badge("草稿待确认生效", shell::Tone::Warning, cx))
                }),
            false,
            cx,
        ))
        .child(card_row(
            "默认需求工作流模式（workflow.mode）",
            if has_legacy_repo_wf {
                "检测到该仓残留历史 workflow.mode 覆写（已自动忽略，仅全局/工作区层生效），可点击一键移除清理。"
            } else if page.scope.repo().is_some() {
                "此项仅支持全局默认与工作区级覆盖，不支持单仓级设置。"
            } else {
                "轻量优先适合小修小改与按需升级；多仓联动或高风险需求仍可由 AI 调用 requirement_plan_draft 升级为受管研发。"
            },
            if page.scope.repo().is_some() {
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .when(has_legacy_repo_wf, |row| {
                        row.child(
                            Button::new("deliv-wf-remove-legacy-repo")
                                .xsmall()
                                .outline()
                                .label("移除历史单仓项")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.mutate_policy(w, cx, |global, pol, scope| {
                                        policy_layer_mut_from(global, pol, scope)
                                            .remove("workflow.mode");
                                    });
                                })),
                        )
                    })
                    .child(
                        Button::new("deliv-wf-goto-ws")
                            .xsmall()
                            .outline()
                            .label("切到工作区层修改")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.switch_policy_scope(PolicyScope::Workspace, w, cx);
                            })),
                    )
                    .into_any_element()
            } else {
                shell::segmented_bar_opt(
                    "deliv-ws-wf-mode-seg",
                    &["继承", "轻量优先", "标准受管", "严格受管"],
                    scope_wf_idx,
                    move |ix, w, cx| {
                        let _ = owner_wf.update(cx, |v, cx| {
                            v.mutate_policy(w, cx, |global, pol, scope| {
                                let l = policy_layer_mut_from(global, pol, scope);
                                match ix {
                                    0 => {
                                        l.remove("workflow.mode");
                                    }
                                    1 => {
                                        l.insert(
                                            "workflow.mode".into(),
                                            Override::Set(vec!["lite".into()]),
                                        );
                                    }
                                    2 => {
                                        l.insert(
                                            "workflow.mode".into(),
                                            Override::Set(vec!["standard".into()]),
                                        );
                                    }
                                    _ => {
                                        l.insert(
                                            "workflow.mode".into(),
                                            Override::Set(vec!["strict".into()]),
                                        );
                                    }
                                }
                            });
                        });
                    },
                )
                .into_any_element()
            },
            true,
            cx,
        ));
        let scope_manual_ov = layer.and_then(|l| l.get("workflow.require_manual_project_approval"));
        let scope_manual_idx = match scope_manual_ov {
            None | Some(Override::Inherit) => Some(0),
            Some(Override::Set(l)) => match l.first().map(String::as_str) {
                Some("false") => Some(1),
                Some("true") => Some(2),
                _ => None,
            },
            _ => None,
        };
        let (draft_differs, draft_conflict) = match page
            .policy
            .effective_manual_project_approval(Some(&page.global_policy))
        {
            Ok((d_val, d_src)) => (
                (d_val, d_src.as_str()) != (*eff_manual, eff_src.as_str()),
                None,
            ),
            Err(e) => (true, Some(e)),
        };
        let owner_manual = cx.weak_entity();
        let approval_card = card(
            "需求立项审核策略",
            Some("默认关闭。仅控制立项阶段是否强制人工确认，不影响 Git 提交/推送、CI/CD 审批或人工验收门禁。"),
            None,
            cx,
        )
        .child(status_row(
            "当前工作区生效状态",
            "桌面端与独立 MCP 实时共用此生效值，无需重启应用。",
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_1p5()
                .items_center()
                .child(shell::badge(
                    if *eff_manual { "开启（须人工确认）" } else { "关闭（满足条件自动立项）" },
                    if *eff_manual { shell::Tone::Warning } else { shell::Tone::Success },
                    cx,
                ))
                .child(shell::badge(format!("来源：{eff_src}"), shell::Tone::Neutral, cx))
                .when(draft_conflict.is_some(), |r| {
                    r.child(shell::badge("草稿存在冲突", shell::Tone::Danger, cx))
                })
                .when(draft_conflict.is_none() && draft_differs, |r| {
                    r.child(shell::badge("草稿待确认生效", shell::Tone::Warning, cx))
                }),
            false,
            cx,
        ))
        .child(card_row(
            "需求立项必须人工审核（workflow.require_manual_project_approval）",
            if page.scope.repo().is_some() {
                "此项仅支持全局默认与工作区级覆盖，不支持单仓级设置。"
            } else {
                "关闭时满足条件自动立项；修改后点击底部「保存并生效」或「保存全局默认」启用。"
            },
            if page.scope.repo().is_some() {
                Button::new("deliv-manual-goto-ws")
                    .xsmall()
                    .outline()
                    .label("切到工作区层修改")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.switch_policy_scope(PolicyScope::Workspace, w, cx);
                    }))
                    .into_any_element()
            } else {
                shell::segmented_bar_opt(
                    "deliv-ws-manual-seg",
                    &["继承", "关闭", "开启"],
                    scope_manual_idx,
                    move |ix, w, cx| {
                        let _ = owner_manual.update(cx, |v, cx| {
                            v.mutate_policy(w, cx, |global, pol, scope| {
                                let l = policy_layer_mut_from(global, pol, scope);
                                match ix {
                                    0 => {
                                        l.remove("workflow.require_manual_project_approval");
                                    }
                                    1 => {
                                        l.insert(
                                            "workflow.require_manual_project_approval".into(),
                                            Override::Set(vec!["false".into()]),
                                        );
                                    }
                                    _ => {
                                        l.insert(
                                            "workflow.require_manual_project_approval".into(),
                                            Override::Set(vec!["true".into()]),
                                        );
                                    }
                                }
                            });
                        });
                    },
                )
                .into_any_element()
            },
            true,
            cx,
        ));

        let delivery_card = card(
            "分轨提交与交付规则",
            Some("隶属策略草稿，保存后核对生效。"),
            None,
            cx,
        )
        .child({
            let branches = Self::branch_choices_for(page);
            self.policy_list_row(
                page,
                "delivery.targets",
                "发布目标分支",
                "默认允许发布的目标分支短名（支持下拉勾选或点击「+ 添加」手填）。",
                &branches,
                false,
                cx,
            )
        })
        .child(self.policy_list_row(
            page,
            "delivery.requires",
            "交付前置门禁",
            "提交/结案前要求满足的门禁项（如 compile, check, test）。",
            &[],
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "delivery.environment",
            "默认交付环境",
            "如 test / staging / prod（可选）。",
            false,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "delivery.business",
            "业务提交消息模板",
            "如 {id} {summary}。",
            false,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "delivery.test_type",
            "测试提交类别",
            "默认 test。",
            false,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "delivery.test_body",
            "测试提交说明标识",
            "默认「测试代码」。",
            false,
            false,
            cx,
        ))
        .child(self.policy_list_row(
            page,
            "delivery.tests",
            "测试文件路径匹配",
            "用于区分测试轨与业务轨。",
            &[],
            false,
            cx,
        ))
        .child(self.policy_list_row(
            page,
            "delivery.private",
            "禁止提交的私有文件",
            "命中时拦截提交。",
            &[],
            false,
            cx,
        ))
        .child(card_row(
            "验收门禁模式",
            "控制结案要求自动核验、人工验收或两者皆备。",
            {
                let vals = ["both", "tests", "human"];
                let cur_ov = layer.and_then(|l| l.get("delivery.validation"));
                let cur_idx = match cur_ov {
                    Some(Override::Set(l)) => l
                        .first()
                        .and_then(|s| vals.iter().position(|&v| v == s.as_str())),
                    _ => None,
                };
                let owner = cx.weak_entity();
                h_flex()
                    .gap_1()
                    .child(shell::segmented_bar_opt(
                        "deliv-val-seg",
                        &["双检", "仅测试", "仅人工"],
                        cur_idx,
                        move |ix, w, cx| {
                            let u = vals[ix].to_owned();
                            let _ = owner.update(cx, |v, cx| {
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    policy_layer_mut_from(global, pol, scope).insert(
                                        "delivery.validation".into(),
                                        Override::Set(vec![u.clone()]),
                                    );
                                });
                            });
                        },
                    ))
                    .when(cur_ov.is_some(), |b| {
                        b.child(
                            Button::new("deliv-val-inh")
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("rotate-ccw").size(px(12.)))
                                .tooltip("恢复继承")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.mutate_policy(w, cx, |global, pol, scope| {
                                        policy_layer_mut_from(global, pol, scope)
                                            .remove("delivery.validation");
                                    });
                                })),
                        )
                    })
            },
            false,
            cx,
        ))
        .child(card_row(
            "结案后工作树处置",
            "结案时默认保留、移除或按次选择。",
            {
                let vals = ["retain_or_remove", "retain", "remove"];
                let cur_ov = layer.and_then(|l| l.get("delivery.cleanup"));
                let cur_idx = match cur_ov {
                    Some(Override::Set(l)) => l
                        .first()
                        .and_then(|s| vals.iter().position(|&v| v == s.as_str())),
                    _ => None,
                };
                let owner = cx.weak_entity();
                h_flex()
                    .gap_1()
                    .child(shell::segmented_bar_opt(
                        "deliv-cln-seg",
                        &["按次选", "保留", "移除"],
                        cur_idx,
                        move |ix, w, cx| {
                            let u = vals[ix].to_owned();
                            let _ = owner.update(cx, |v, cx| {
                                v.mutate_policy(w, cx, |global, pol, scope| {
                                    policy_layer_mut_from(global, pol, scope).insert(
                                        "delivery.cleanup".into(),
                                        Override::Set(vec![u.clone()]),
                                    );
                                });
                            });
                        },
                    ))
                    .when(cur_ov.is_some(), |b| {
                        b.child(
                            Button::new("deliv-cln-inh")
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("rotate-ccw").size(px(12.)))
                                .tooltip("恢复继承")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.mutate_policy(w, cx, |global, pol, scope| {
                                        policy_layer_mut_from(global, pol, scope)
                                            .remove("delivery.cleanup");
                                    });
                                })),
                        )
                    })
            },
            true,
            cx,
        ));

        v_flex()
            .flex_1()
            .min_h_0()
            .child(scroll_column(
                "settings-delivery-scroll",
                vec![
                    self.scope_bar(page, cx).into_any_element(),
                    workflow_mode_card.into_any_element(),
                    approval_card.into_any_element(),
                    delivery_card.into_any_element(),
                ],
                cx,
            ))
            .child(self.policy_footer(page, cx))
    }
}
