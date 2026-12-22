//! 设置页「工作区、工作树与文档策略」分区视图。

use super::*;

impl WorkspacePreview {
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
        let catalog = self.session.catalog.clone();
        let Some(prof) = self.session.profile.clone() else {
            return;
        };
        if let Some(s) = &mut self.settings {
            s.notice = Some((
                format!("正在按当前仓库自动生成「{}」…", kind.title()),
                false,
            ));
            cx.notify();
        }
        let task = cx.background_spawn(async move {
            let port = LocalWorkspace::new(db.clone(), catalog);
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
            db.save_discovery_text(key, &disc_text)?;
            db.save_policy_draft_text(key, &pol_text)?;
            db.save_cicd_config(key, &generated.cicd)?;
            let mut summary = generated.summary.clone();
            let mut bound_docs = None;
            let knowledge_dir = prof.workspace.root.path.join("knowledge");
            if knowledge_dir.is_dir()
                && knowledge_dir.canonicalize().ok().as_deref() == Some(knowledge_dir.as_path())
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
                                        if !id.is_empty() && !field.is_empty() && !values.is_empty()
                                        {
                                            s.discovery.providers.push(Provider {
                                                id,
                                                field,
                                                requires,
                                                priority: 10,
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
                                        v.apply_preset_profile(pk, w, cx);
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

    /// 分支角色、模板挂载与任务工作树命名规则。
    pub(super) fn settings_worktrees(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        let pack = page.policy.pack;
        let layer = policy_layer(&page.policy, &page.scope_repo);
        let cur_place = layer.and_then(|l| l.get("template.placement"));
        let cur_when = layer.and_then(|l| l.get("sync.when"));
        let cur_method = layer.and_then(|l| l.get("sync.method"));
        let cur_slug_style = layer.and_then(|l| l.get("task.slug_style"));
        let cur_slug_max = layer.and_then(|l| l.get("task.slug_max_chars"));

        let preset_card = card(
            "预设与模板挂载",
            None,
            Some(
                Button::new("wt-quick-preset")
                    .xsmall()
                    .outline()
                    .icon(shell::icon("rocket").size(px(12.)))
                    .label("一键装配全栈多仓预设")
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.apply_preset_profile(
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
                    let mut seg = shell::segmented_wrap(cx);
                    for (pk, id, label) in [
                        (Pack::General, "pack-gen", "通用"),
                        (Pack::Fixed, "pack-fix", "固定模板"),
                        (Pack::GitFlow, "pack-gf", "Git Flow"),
                        (Pack::TrunkBased, "pack-tb", "主干开发"),
                    ] {
                        seg = seg.child(
                            shell::segmented_item(id, pack == pk, cx)
                                .child(label)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.mutate_policy(w, cx, |pol, _| pol.pack = pk);
                                })),
                        );
                    }
                    seg
                },
                false,
                cx,
            ))
            .child(card_row(
                "模板放置方式",
                "选择仅引用、固定模板树、主目录或直取上游。",
                {
                    let mut seg = shell::segmented_wrap(cx);
                    for (val, label) in [
                        ("reference", "仅引用"),
                        ("fixed", "固定树"),
                        ("primary", "主目录"),
                        ("direct", "直取"),
                    ] {
                        let active = matches!(cur_place, Some(Override::Use(u)) if u == val);
                        let u = val.to_owned();
                        seg = seg.child(
                            shell::segmented_item(SharedString::from(format!("wt-pl-{val}")), active, cx)
                                .child(label)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.mutate_policy(w, cx, |pol, scope| {
                                        policy_layer_mut(pol, scope)
                                            .insert("template.placement".into(), Override::Use(u.clone()));
                                    });
                                })),
                        );
                    }
                    h_flex()
                        .gap_1()
                        .child(seg)
                        .when(cur_place.is_some(), |b| {
                            b.child(
                                Button::new("wt-pl-inh")
                                    .xsmall()
                                    .ghost()
                                    .icon(shell::icon("rotate-ccw").size(px(12.)))
                                    .tooltip("恢复继承")
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.mutate_policy(w, cx, |pol, scope| {
                                            policy_layer_mut(pol, scope).remove("template.placement");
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
                "上游同步时机",
                "何时提示预览并同步上游分支。",
                {
                    let mut seg = shell::segmented_wrap(cx);
                    for (val, label) in [
                        ("before_create", "建树前"),
                        ("notify_only", "仅提醒"),
                        ("per_plan", "逐仓选"),
                    ] {
                        let active = matches!(cur_when, Some(Override::Set(l)) if l.first().map(String::as_str) == Some(val));
                        let u = val.to_owned();
                        seg = seg.child(
                            shell::segmented_item(SharedString::from(format!("wt-when-{val}")), active, cx)
                                .child(label)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.mutate_policy(w, cx, |pol, scope| {
                                        policy_layer_mut(pol, scope)
                                            .insert("sync.when".into(), Override::Set(vec![u.clone()]));
                                    });
                                })),
                        );
                    }
                    seg
                },
                false,
                cx,
            ))
            .child(card_row(
                "上游同步方式",
                "选择合并、仅快进或获准后变基。",
                {
                    let mut seg = shell::segmented_wrap(cx);
                    for (val, label) in [
                        ("merge", "合并"),
                        ("ff_only", "仅快进"),
                        ("rebase", "变基"),
                    ] {
                        let active = matches!(cur_method, Some(Override::Set(l)) if l.first().map(String::as_str) == Some(val));
                        let u = val.to_owned();
                        seg = seg.child(
                            shell::segmented_item(SharedString::from(format!("wt-mth-{val}")), active, cx)
                                .child(label)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.mutate_policy(w, cx, |pol, scope| {
                                        policy_layer_mut(pol, scope)
                                            .insert("sync.method".into(), Override::Set(vec![u.clone()]));
                                    });
                                })),
                        );
                    }
                    seg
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
        .child(self.policy_field_row(page, "task.path", "任务工作树路径", "相对工作区根的安全路径。", false, false, cx))
        .child(self.policy_field_row(page, "task.branch", "任务分支名模板", "新建需求分支的命名格式。", false, false, cx))
        .child(card_row(
            "需求简述风格",
            "配置为「简短中文」时，手填英文也会拒绝并要求调用方重新生成简短中文概述。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for (val, label) in [
                    ("doc_slug", "沿用简称"),
                    ("zh_short", "简短中文"),
                    ("ascii", "英文短标"),
                ] {
                    let active = matches!(cur_slug_style, Some(Override::Set(l)) if l.first().map(String::as_str) == Some(val));
                    let u = val.to_owned();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("wt-slug-style-{val}")),
                            active,
                            cx,
                        )
                        .child(label)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.mutate_policy(w, cx, |pol, scope| {
                                policy_layer_mut(pol, scope)
                                    .insert("task.slug_style".into(), Override::Set(vec![u.clone()]));
                            });
                        })),
                    );
                }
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
                                    v.mutate_policy(w, cx, |pol, scope| {
                                        policy_layer_mut(pol, scope).remove("task.slug_style");
                                    });
                                })),
                        )
                    })
            },
            false,
            cx,
        ))
        .child(card_row(
            "简述最大字数",
            "限制工作树与分支名中 {slug} 的字数上限（policy.json 支持 4–32）。",
            {
                let mut seg = shell::segmented_wrap(cx);
                for val in ["8", "10", "12", "16", "24"] {
                    let active = matches!(cur_slug_max, Some(Override::Set(l)) if l.first().map(String::as_str) == Some(val));
                    let u = val.to_owned();
                    seg = seg.child(
                        shell::segmented_item(
                            SharedString::from(format!("wt-slug-max-{val}")),
                            active,
                            cx,
                        )
                        .child(format!("{val} 字"))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.mutate_policy(w, cx, |pol, scope| {
                                policy_layer_mut(pol, scope).insert(
                                    "task.slug_max_chars".into(),
                                    Override::Set(vec![u.clone()]),
                                );
                            });
                        })),
                    );
                }
                h_flex()
                    .gap_1()
                    .child(seg)
                    .when(cur_slug_max.is_some(), |b| {
                        b.child(
                            Button::new("wt-slug-max-inh")
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("rotate-ccw").size(px(12.)))
                                .tooltip("恢复继承")
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.mutate_policy(w, cx, |pol, scope| {
                                        policy_layer_mut(pol, scope).remove("task.slug_max_chars");
                                    });
                                })),
                        )
                    })
            },
            false,
            cx,
        ))
        .child(self.policy_field_row(page, "role.upstream", "上游基准分支", "如 develop 或 main。", false, false, cx))
        .child(self.policy_field_row(page, "role.template", "模板分支角色", "如 local。", false, false, cx))
        .child(self.policy_field_row(page, "base.template", "模板派生来源", "默认为 upstream。", false, false, cx))
        .child(self.policy_field_row(page, "init.copy", "建树复制白名单", "逗号分隔的相对路径。", true, false, cx))
        .child(self.policy_field_row(page, "init.link", "建树软链白名单", "逗号分隔的相对路径。", true, false, cx))
        .child(self.policy_field_row(page, "installer", "依赖安装命令", "逗号分隔程序与参数，如 pnpm, install。", true, true, cx));

        let pattern_card = card(
            "分支角色匹配模式",
            Some("供分支识别与工作流辅助判断。"),
            None,
            cx,
        )
        .child(self.policy_field_row(
            page,
            "branch.pattern.feature",
            "特性分支",
            "如 feature/* 或 feat/*",
            false,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "branch.pattern.release",
            "发布分支",
            "如 release/*",
            false,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "branch.pattern.hotfix",
            "热修分支",
            "如 hotfix/*",
            false,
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
                    naming_card.into_any_element(),
                    pattern_card.into_any_element(),
                ],
                cx,
            ))
            .child(self.policy_footer(cx))
    }

    /// 需求文档位置、命名、编号规则与分轨交付设置。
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
                .gap_1p5()
                .items_center()
                .child(
                    div()
                        .w(px(64.))
                        .child(Input::new(&page.inputs.doc_session_width).small()),
                )
                .child(
                    div()
                        .w(px(64.))
                        .child(Input::new(&page.inputs.doc_session_start).small()),
                )
                .child(
                    div()
                        .w(px(64.))
                        .child(Input::new(&page.inputs.doc_session_sep).small()),
                ),
            false,
            cx,
        ));
        for (idx, slot) in session_cfg.slots.iter().enumerate() {
            let auto_on = slot.auto_create;
            let desc = format!(
                "{} · .{} · {}",
                slot.key,
                slot.extension,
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
                                if let Some(page) = &mut v.settings
                                    && let Some(s) =
                                        page.docs.layout.session_docs.slots.get_mut(idx)
                                {
                                    s.auto_create = *on;
                                    Self::sync_editors_from_models(page, w, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("del-doc-slot", idx))
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("trash").size(px(12.)))
                            .tooltip("移除预设槽位")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                if let Some(page) = &mut v.settings
                                    && idx < page.docs.layout.session_docs.slots.len()
                                {
                                    page.docs.layout.session_docs.slots.remove(idx);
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
                        Button::new(("del-extra-dir", idx))
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("trash").size(px(12.)))
                            .tooltip("移除额外目录")
                            .on_click(cx.listener(move |v, _, w, cx| {
                                if let Some(page) = &mut v.settings
                                    && idx < page.docs.layout.extra_dirs.len()
                                {
                                    page.docs.layout.extra_dirs.remove(idx);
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

        let script_hint = format!("默认支持 {}。", DEFAULT_SCRIPT_EXTENSIONS.join(", "));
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
                        page.docs.layout.enable_script_docs = *on;
                        Self::sync_editors_from_models(page, w, cx);
                    }
                    cx.notify();
                })),
            false,
            cx,
        ))
        .child(card_row(
            "允许的扩展名",
            script_hint,
            div()
                .w(px(260.))
                .child(Input::new(&page.inputs.doc_script_exts).small()),
            true,
            cx,
        ));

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
                true,
                cx,
            ))
        } else {
            card(
                "本地索引与健康维护",
                Some("打开「文档」视图初始化后可查看 SQLite FTS5 v2 索引统计并一键重建。"),
                None,
                cx,
            )
        };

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

    /// 独立「工作流与交付」设置页：管理 `policy.json` 四级策略中的工作流与分轨交付规则。
    pub(super) fn settings_delivery(&self, page: &SettingsPage, cx: &Context<Self>) -> Div {
        let delivery_card = card(
            "分轨提交与交付规则",
            Some("隶属策略草稿，保存后核对生效。"),
            None,
            cx,
        )
        .child(self.policy_field_row(
            page,
            "workflow.mode",
            "研发工作流模式",
            "standard / lite / strict。",
            false,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "delivery.targets",
            "发布目标分支",
            "逗号分隔的默认目标分支短名。",
            true,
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
        .child(self.policy_field_row(
            page,
            "delivery.tests",
            "测试文件路径匹配",
            "用于区分测试轨与业务轨。",
            true,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "delivery.private",
            "禁止提交的私有文件",
            "命中时拦截提交。",
            true,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "delivery.validation",
            "验收门禁模式",
            "both / tests / human。",
            false,
            false,
            cx,
        ))
        .child(self.policy_field_row(
            page,
            "delivery.cleanup",
            "结案后工作树处置",
            "默认 retain_or_remove。",
            false,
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
                    delivery_card.into_any_element(),
                ],
                cx,
            ))
            .child(self.policy_footer(cx))
    }
}
