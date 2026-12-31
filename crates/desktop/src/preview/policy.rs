//! 首页的配置预览。沿用窗口的请求序号、取消、焦点、停靠栏和确认方式。

use super::*;
use gitspace_application::policy::{PlanSnapshot, confirm_policy, preview_policy};
use gitspace_domain::{
    Head,
    discovery::Resolution,
    policy::{Method, Pack, Placement, Timing},
};
use gpui_kit::component::tooltip::Tooltip;

/// 每个预览只保留当前工作区的计划与列表位置。
pub(super) struct PolicyPage {
    pub(super) plan: PolicyPlan,
    selected: usize,
    scroll: UniformListScrollHandle,
    only_overrides: bool,
    collapsed: BTreeSet<&'static str>,
}

impl PolicyPage {
    /// 状态行明确区分阻断和无修改，预览不会自动启用。
    pub(super) fn status(&self) -> String {
        let conflicts = self
            .plan
            .repositories()
            .iter()
            .filter(|p| p.proposed.conflicted())
            .count();
        let pack = match self.plan.pack() {
            Pack::General => "通用",
            Pack::Fixed => "固定模板",
            Pack::GitFlow => "Git Flow",
            Pack::TrunkBased => "主干开发",
        };
        let message = if conflicts > 0 {
            format!("{conflicts} 仓存在冲突，请查看来源")
        } else if self.plan.source() == Source::Active {
            "当前生效值 · 编辑 policy.json 后点「预览草稿」".into()
        } else if self.plan.can_apply() {
            format!(
                "影响 {} 仓 · 仅更新本区配置，不执行 Git 或安装",
                self.plan.affected()
            )
        } else {
            "与当前版本一致，无需启用".into()
        };
        format!("{pack}预设   ·   {message}   ·   ⌘R 刷新")
    }
}

impl WorkspacePreview {
    /// 复用登记扫描入口，只在用户请求时求值。
    pub(super) fn load_policy(
        &mut self,
        source: Source,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(db) = self.workspace_db() else { return };
        let catalog = self.session.catalog.clone();
        self.run_read(
            Lane::Policy,
            "核对本区策略",
            Some(format!("{source:?}")),
            window,
            cx,
            move |db, cancel| {
                let reader = LocalWorkspace::with_cancel(db.clone(), catalog.clone(), cancel);
                preview_policy(&db, &reader, &catalog, source)
                    .map(|plan| Outcome::Policy(Box::new(plan)))
            },
        );
        let _ = db;
    }

    /// 在同一工作区切换生效值和草稿时保持仓选择。
    pub(super) fn show_policy(
        &mut self,
        plan: PolicyPlan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self
            .policy
            .as_ref()
            .and_then(|page| page.plan.repositories().get(page.selected))
            .and_then(|row| {
                plan.repositories()
                    .iter()
                    .position(|r| r.checkout == row.checkout)
            })
            .unwrap_or(0);
        let (scroll, only_overrides, collapsed) = self
            .policy
            .take()
            .map(|page| (page.scroll, page.only_overrides, page.collapsed))
            .unwrap_or_else(|| {
                (
                    UniformListScrollHandle::default(),
                    false,
                    BTreeSet::from(["tech"]),
                )
            });
        self.policy = Some(PolicyPage {
            plan,
            selected,
            scroll,
            only_overrides,
            collapsed,
        });
        window.focus(&self.focus, cx);
    }

    /// 键盘只改变行与详情，回车不提交。
    pub(super) fn navigate_policy(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() || window.has_active_dialog(cx) {
            return;
        }
        let Some(page) = &mut self.policy else { return };
        match key {
            "up" => page.selected = page.selected.saturating_sub(1),
            "down" => {
                page.selected =
                    (page.selected + 1).min(page.plan.repositories().len().saturating_sub(1))
            }
            "enter" => self.pinned = Some(true),
            _ => return,
        }
        page.scroll
            .scroll_to_item(page.selected, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// 紧凑双栏，窄屏保留计划和主动作，点击一行停靠来源。
    pub(super) fn policy_body(
        &self,
        page: &PolicyPage,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let plan = &page.plan;
        let mut bar = shell::toolbar(cx);
        for (id, label, source) in [
            ("active-policy", "生效值", Source::Active),
            ("draft-policy", "预览草稿", Source::Draft),
            ("previous-policy", "上一版", Source::Previous),
        ] {
            if source == Source::Previous && plan.version().is_none() {
                continue;
            }
            bar =
                bar.child(
                    shell::pill(id, label.into(), plan.source() == source)
                        .disabled(self.busy())
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.load_policy(source, window, cx)
                        })),
                );
        }
        bar = bar.child(div().flex_1());
        if plan.can_apply() {
            bar = bar.child(
                Button::new("review-policy")
                    .small()
                    .primary()
                    .disabled(self.busy())
                    .label(if plan.source() == Source::Previous {
                        "核对回退"
                    } else {
                        "核对启用"
                    })
                    .on_click(cx.listener(|view, _, window, cx| view.review_policy(window, cx))),
            );
        }
        bar = bar.child(
            Button::new("exit-policy-preview")
                .small()
                .outline()
                .icon(shell::icon("arrow-left").size(px(12.)))
                .label("退出预览")
                .on_click(cx.listener(|view, _, window, cx| view.cancel(window, cx))),
        );
        let list = uniform_list(
            "policy-repos",
            plan.repositories().len(),
            cx.processor(|view, range: std::ops::Range<usize>, window, cx| {
                range
                    .filter_map(|i| view.policy_row(i, window, cx))
                    .collect()
            }),
        )
        .track_scroll(&page.scroll)
        .flex_1()
        .min_h_0()
        .mx_1();
        let mut panel = shell::panel(cx)
            .flex_1()
            .child(bar)
            .child(
                h_flex()
                    .px_3()
                    .h(px(28.))
                    .gap_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(div().flex_1().child("仓库 / 当前分支"))
                    .child(div().flex_1().child("挂载 / 同步"))
                    .child(div().w(px(54.)).child("影响")),
            )
            .child(list);
        if let (Ok(db), Some(key)) = (&self.registry, self.session.catalog.active) {
            let draft_path = db.policy_path(key).display().to_string();
            panel = panel.child(
                h_flex()
                    .flex_shrink_0()
                    .h(px(36.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted.opacity(0.24))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("可在设置页可视化编辑或套用场景预设，保存后点击「预览草稿」核对生效。"),
                    )
                    .child(
                        Button::new("policy-open-settings")
                            .xsmall()
                            .outline()
                            .icon(shell::icon("settings").size(px(12.)))
                            .label("前往设置")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.open_settings_section(
                                    settings::SettingsSection::Workspace,
                                    w,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("policy-copy-path")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("copy").size(px(12.)))
                            .tooltip("复制策略草稿路径")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    draft_path.clone(),
                                ));
                            }),
                    ),
            );
        }
        let mut body = h_flex().flex_1().min_w_0().h_full().gap_2().child(panel);
        if self.docked(window)
            && let Some(row) = plan.repositories().get(page.selected)
        {
            let width = if window.viewport_size().width < px(1100.) {
                340.
            } else {
                440.
            };
            body = body.child(
                shell::panel(cx)
                    .w(px(width))
                    .flex_shrink_0()
                    .child(
                        shell::toolbar(cx)
                            .child(shell::title(format!(
                                "策略详情 · {}",
                                self.repo_display_name(&row.checkout.relative_path)
                            )))
                            .child(div().flex_1())
                            .child({
                                let owner = cx.weak_entity();
                                shell::segmented_bar(
                                    "pol-filter-seg",
                                    &["重点与覆写", "全部配置"],
                                    usize::from(!page.only_overrides),
                                    move |ix, _, cx| {
                                        let only_ov = ix == 0;
                                        let _ = owner.update(cx, |v, cx| {
                                            if let Some(p) = &mut v.policy {
                                                p.only_overrides = only_ov;
                                                cx.notify();
                                            }
                                        });
                                    },
                                )
                            }),
                    )
                    .child(self.policy_details(page, row, cx)),
            );
        }
        body.into_any_element()
    }

    /// 只为可见仓生成行。详情可复制完整值和冲突依据。
    fn policy_row(&self, i: usize, window: &Window, cx: &Context<Self>) -> Option<Stateful<Div>> {
        let page = self.policy.as_ref()?;
        let row = page.plan.repositories().get(i)?;
        let selected = page.selected == i;
        let effect = if row.proposed.conflicted() {
            "冲突"
        } else if row.changed() {
            "变更"
        } else if page.plan.source() == Source::Active {
            "生效"
        } else {
            "未变"
        };
        let head = match &row.head {
            Head::Branch(name) => name.clone(),
            Head::Detached(oid) => format!("游离 {oid}"),
        };
        Some(
            shell::row(
                ("policy-row", i),
                selected,
                selected && self.focus.is_focused(window),
                cx,
            )
            .child(shell::text(
                ("policy-repo", i),
                format!(
                    "{}  ·  {head}",
                    self.repo_display_name(&row.checkout.relative_path)
                ),
            ))
            .child(shell::text(("policy-action", i), summary(row)))
            .child(
                div()
                    .w(px(54.))
                    .text_xs()
                    .text_color(if row.proposed.conflicted() {
                        cx.theme().danger
                    } else {
                        cx.theme().muted_foreground
                    })
                    .child(effect),
            )
            .on_click(cx.listener(move |view, _, window, cx| {
                if let Some(page) = &mut view.policy {
                    page.selected = i;
                }
                view.pinned = Some(true);
                window.focus(&view.focus, cx);
                cx.notify();
            })),
        )
    }

    /// 将单个字段归类并翻译为精炼中文名称，便于分组卡片高密度阅读。
    fn policy_details(
        &self,
        page: &PolicyPage,
        row: &PlanSnapshot,
        cx: &Context<Self>,
    ) -> AnyElement {
        let plan = &page.plan;
        let ver_label = plan
            .version()
            .map(|id| {
                let s = id.to_string();
                if s.len() > 8 {
                    format!("版本 {}", &s[..8])
                } else {
                    format!("版本 {s}")
                }
            })
            .unwrap_or_else(|| "内置预设".into());
        let mut content = v_flex().w_full().p_3().gap_2p5();

        // 顶部紧凑结论卡
        let mut top_card = v_flex()
            .w_full()
            .flex_shrink_0()
            .rounded(px(8.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted.opacity(0.24))
            .p_2p5()
            .gap_1p5()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(shell::badge(ver_label, shell::Tone::Primary, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child(summary(row)),
                    ),
            );
        if let Some(template) = &row.proposed.template
            && let Placement::FixedTree(path) = &template.placement
        {
            top_card = top_card.child(
                div()
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("模板树：{}", path.display())),
            );
        }
        if let Some(argv) = &row.proposed.installer {
            top_card = top_card.child(
                div()
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("安装命令：{}", argv.join(" "))),
            );
        }
        if row.proposed.conflicted() {
            let conflict_count = row
                .proposed
                .fields
                .values()
                .filter(|f| f.conflict.is_some())
                .count();
            top_card = top_card.child(
                h_flex()
                    .gap_1p5()
                    .items_start()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(
                        shell::icon("circle-alert")
                            .size(px(12.))
                            .mt(px(2.))
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .child(format!(
                                "检测到 {conflict_count} 项策略冲突，请查看下方标红原因；可在设置页调整命令策略或修正草稿后点击「预览草稿 → 核对启用」。"
                            )),
                    ),
            );
        }
        for msg in &row.proposed.pending {
            top_card = top_card.child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .text_xs()
                    .text_color(cx.theme().warning)
                    .child(shell::icon("triangle-alert").size(px(12.)))
                    .child(div().flex_1().min_w_0().child(msg.clone())),
            );
        }
        content = content.child(top_card);

        // 将字段按 5 个业务分组归类
        let group_order = [
            ("branch", "分支与工作树挂载"),
            ("tool", "工具链与打开方式"),
            ("delivery", "交付与提交规范"),
            ("ops", "运维与 CI/CD"),
            ("mcp", "MCP 与权限上限"),
        ];
        type PolicyGroupRows<'a> =
            Vec<(&'a String, Option<&'a Resolution>, Option<&'a Resolution>)>;
        let mut grouped: std::collections::BTreeMap<&'static str, PolicyGroupRows<'_>> =
            std::collections::BTreeMap::new();
        let keys: BTreeSet<&String> = row
            .active
            .fields
            .keys()
            .chain(row.proposed.fields.keys())
            .collect();
        for key in keys {
            let old = row.active.fields.get(key);
            let next = row.proposed.fields.get(key);
            let changed = old != next;
            let (grp, _) = policy_field_meta(key);
            let is_override = next.is_some_and(|r| {
                r.conflict.is_some()
                    || r.disabled
                    || r.trace.iter().any(|t| {
                        !t.contains("恢复继承")
                            && !t.contains("Inherit")
                            && (t.starts_with("仓库")
                                || t.starts_with("工作区")
                                || t.starts_with("需求")
                                || t.starts_with("预设 · ")
                                || t.starts_with("全局"))
                    })
            });
            if page.only_overrides && !changed && !is_override {
                continue;
            }
            grouped.entry(grp).or_default().push((key, old, next));
        }

        let mut shown_any = false;
        for (gid, gtitle) in group_order {
            let Some(items) = grouped.get(gid) else {
                continue;
            };
            if items.is_empty() {
                continue;
            }
            shown_any = true;
            let folded = page.collapsed.contains(gid);
            let mut card = v_flex()
                .w_full()
                .flex_shrink_0()
                .rounded(px(8.))
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().background)
                .overflow_hidden()
                .child(
                    h_flex()
                        .id(SharedString::from(format!("pol-grp-{gid}")))
                        .px_2p5()
                        .py_1p5()
                        .gap_1p5()
                        .items_center()
                        .cursor_pointer()
                        .bg(cx.theme().muted.opacity(0.32))
                        .when(!folded, |el| {
                            el.border_b_1().border_color(cx.theme().border.opacity(0.7))
                        })
                        .hover(|s| s.bg(cx.theme().list_hover))
                        .child(
                            shell::icon(if folded {
                                "chevron-right"
                            } else {
                                "chevron-down"
                            })
                            .size(px(12.))
                            .text_color(cx.theme().muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(gtitle),
                        )
                        .child(shell::count_badge(items.len(), cx))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(p) = &mut v.policy {
                                if !p.collapsed.remove(gid) {
                                    p.collapsed.insert(gid);
                                }
                                cx.notify();
                            }
                        })),
                );
            if !folded {
                for (ri, (key, old, next)) in items.iter().enumerate() {
                    let (_, label) = policy_field_meta(key);
                    let changed = old != next;
                    let (src_label, src_tone) = source_badge(*next);
                    let val_text = if let Some(field) = next {
                        let cur = value(field);
                        if changed && let Some(prev) = old {
                            format!("{} → {cur}", short_value(&value(prev)))
                        } else {
                            short_value(&cur)
                        }
                    } else {
                        "恢复继承".into()
                    };
                    let tip_text = format!(
                        "{label}（{key}）\n生效值：{}\n来源：{}",
                        next.map(value).unwrap_or_else(|| "恢复继承".into()),
                        next.map(|f| {
                            if f.trace.is_empty() {
                                "内置默认".into()
                            } else {
                                f.trace.join("\n")
                            }
                        })
                        .unwrap_or_default()
                    );
                    let conflict_msg = next.and_then(|f| f.conflict.clone());
                    let is_conflict = conflict_msg.is_some();
                    card = card.child(
                        v_flex()
                            .id(SharedString::from(format!("pol-item-{gid}-{ri}")))
                            .w_full()
                            .px_2p5()
                            .py_1p5()
                            .gap_1()
                            .when(ri > 0, |el| {
                                el.border_t_1()
                                    .border_color(cx.theme().border.opacity(0.45))
                            })
                            .when(is_conflict, |el| el.bg(cx.theme().danger.opacity(0.06)))
                            .when(!is_conflict && changed, |el| {
                                el.bg(cx.theme().primary.opacity(0.05))
                            })
                            .tooltip(move |w, cx| Tooltip::new(tip_text.clone()).build(w, cx))
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(label),
                                    )
                                    .child(shell::badge(src_label, src_tone, cx))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_right()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_size(crate::themes::type_scale(cx).caption)
                                            .text_color(if is_conflict {
                                                cx.theme().danger
                                            } else {
                                                cx.theme().muted_foreground
                                            })
                                            .child(val_text),
                                    ),
                            )
                            .when_some(conflict_msg, |el, reason| {
                                el.child(
                                    div()
                                        .w_full()
                                        .text_size(crate::themes::type_scale(cx).caption)
                                        .line_height(px(16.))
                                        .text_color(cx.theme().danger)
                                        .whitespace_normal()
                                        .child(format!("冲突原因：{reason}")),
                                )
                            }),
                    );
                }
            }
            content = content.child(card);
        }
        if !shown_any {
            content = content.child(shell::empty(
                "sliders-horizontal",
                if page.only_overrides {
                    "暂无覆写或变更项"
                } else {
                    "暂无策略项"
                },
                "可切换上方「全部配置」查看内置默认值，或前往设置一键套用场景预设。",
                cx,
            ));
        }

        // 底部默认折叠「技术核验摘要」
        let tech_folded = page.collapsed.contains("tech");
        let mut tech_card = v_flex()
            .w_full()
            .flex_shrink_0()
            .rounded(px(8.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(shell::elevated_bg(cx))
            .overflow_hidden()
            .child(
                h_flex()
                    .id("pol-grp-tech")
                    .px_2p5()
                    .py_1p5()
                    .gap_1p5()
                    .items_center()
                    .cursor_pointer()
                    .bg(cx.theme().muted.opacity(0.28))
                    .hover(|s| s.bg(cx.theme().list_hover))
                    .child(
                        shell::icon(if tech_folded {
                            "chevron-right"
                        } else {
                            "chevron-down"
                        })
                        .size(px(12.))
                        .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().muted_foreground)
                            .child("技术核验摘要"),
                    )
                    .on_click(cx.listener(|v, _, _, cx| {
                        if let Some(p) = &mut v.policy {
                            if !p.collapsed.remove("tech") {
                                p.collapsed.insert("tech");
                            }
                            cx.notify();
                        }
                    })),
            );
        if !tech_folded {
            for (i, (k, val)) in [
                (
                    "当前提交",
                    row.oid.clone().unwrap_or_else(|| "尚无提交".into()),
                ),
                ("输入摘要", row.inputs.0.clone()),
                ("配置摘要", row.config.0.clone()),
                ("计划摘要", plan.digest().0.clone()),
            ]
            .into_iter()
            .enumerate()
            {
                tech_card = tech_card.child(shell::field(i + 1, k, val, cx));
            }
        }
        div()
            .id(("policy-details", page.selected))
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .child(content.child(tech_card))
            .into_any_element()
    }

    /// 不绑定默认确认。只从对话框专用按钮消费原始预览，过期请求拒绝复用。
    fn review_policy(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = &self.policy else { return };
        let plan = &page.plan;
        if !plan.can_apply() || self.busy() {
            return;
        }
        let title = if plan.source() == Source::Previous {
            "确认回退策略"
        } else {
            "确认启用策略"
        };
        let list = plan
            .repositories()
            .iter()
            .filter(|r| r.changed())
            .map(|r| {
                format!(
                    "{}   ·   {}",
                    self.repo_display_name(&r.checkout.relative_path),
                    summary(r)
                )
            })
            .collect::<Vec<_>>();
        let digest = plan.digest().0.clone();
        let view = cx.weak_entity();
        let ticket = self.ticket;
        let Some(profile) = &self.session.profile else {
            return;
        };
        let root = profile.workspace.root.path.display().to_string();
        let show_tech = cx.new(|_| false);
        window.open_alert_dialog(cx, move |dialog, _, cx| {
            let view = view.clone();
            let cancel = Button::new("recheck-policy")
                .small()
                .label("返回预览")
                .on_click(|_, window, cx| window.close_dialog(cx));
            let apply = Button::new("activate-policy")
                .small()
                .primary()
                .label(title)
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    let _ = view.update(cx, |this, cx| {
                        if this.ticket != ticket || this.busy() {
                            return;
                        }
                        let Some(page) = this.policy.take() else {
                            return;
                        };
                        let catalog = this.session.catalog.clone();
                        this.run("复核并启用策略", None, window, cx, move |db| {
                            let reader = LocalWorkspace::new(db.clone(), catalog);
                            confirm_policy(&db, &reader, page.plan)
                                .map(|receipt| Outcome::Applied(Box::new(receipt)))
                        });
                    });
                });
            let mut diff_inner = v_flex().w_full().gap_1p5();
            if list.is_empty() {
                diff_inner = diff_inner.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("仅差量声明有变化，当前仓参数不变"),
                );
            } else {
                for (i, line) in list.iter().enumerate() {
                    diff_inner = diff_inner.child(
                        div()
                            .w_full()
                            .when(i > 0, |el| {
                                el.pt_1p5()
                                    .border_t_1()
                                    .border_color(cx.theme().border.opacity(0.45))
                            })
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .whitespace_normal()
                            .child(line.clone()),
                    );
                }
            }
            let diff_card = shell::dialog_scroll_card("policy-diff", px(200.), diff_inner, cx);
            let body = v_flex()
                .w_full()
                .gap_3()
                .child(shell::dialog_kv_card(
                    &[("工作区根目录", root.clone())],
                    true,
                    cx,
                ))
                .child(
                    v_flex()
                        .w_full()
                        .gap_1p5()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("变更清单 · {}", list.len())),
                        )
                        .child(diff_card),
                )
                .child(shell::dialog_fingerprint_toggle(
                    "policy-tech-toggle",
                    "技术核对与审计指纹",
                    show_tech.clone(),
                    vec![(1, "计划摘要", digest.clone())],
                    vec![],
                    cx,
                ))
                .child(shell::dialog_notice(
                    "info",
                    "仅保存本区配置版本及审计。不会运行 Git 写操作、安装或覆盖草稿。可通过「上一版」复核回退。",
                    shell::Tone::Neutral,
                    cx,
                ));
            dialog
                .width(px(560.))
                .title(title)
                .child(body)
                .footer(DialogFooter::new().child(cancel).child(apply))
        });
    }
}

/// 摘要直接读取参数。提醒和逐次决定不是立即同步。
pub(super) fn summary(row: &PlanSnapshot) -> String {
    let placement = match row.proposed.template.as_ref().map(|t| &t.placement) {
        Some(Placement::RefOnly) => "仅引用",
        Some(Placement::FixedTree(_)) => "固定树",
        Some(Placement::MainCheckout) => "主目录",
        Some(Placement::Upstream) => "直取上游",
        None => "无挂载参数",
    };
    let Some(sync) = &row.proposed.sync else {
        return format!("{placement} · 无同步步骤");
    };
    let timing = match sync.when {
        Timing::BeforeCreate => "建树前",
        Timing::NotifyOnly => "仅提醒",
        Timing::PerPlan => "逐次选择",
    };
    let method = match sync.method {
        Method::FastForward => "仅快进",
        Method::Merge => "合并",
        Method::Rebase => "变基",
    };
    format!("{placement} · {timing} · {method}")
}

/// 区分无候选、禁用和清空，保留可复制的精确列表值。
fn value(field: &Resolution) -> String {
    if let Some(error) = &field.conflict {
        return format!("冲突 · {error}");
    }
    if field.disabled {
        return "已禁用".into();
    }
    if field.values.is_empty() {
        return if field.trace.is_empty() {
            "未命中"
        } else {
            "空值"
        }
        .into();
    }
    field.values.join("、")
}

/// 将字段键归入 5 大业务分组并映射为精炼中文名。
pub(super) fn policy_field_meta(key: &str) -> (&'static str, String) {
    match key {
        "template.placement" => ("branch", "模板挂载方式".into()),
        "template.path" => ("branch", "固定模板路径".into()),
        "checkout.default" => ("branch", "默认工作目录".into()),
        "worktree.auto_sync_init_files" => ("branch", "建树自动同步配置".into()),
        "git.generated_files" => ("branch", "构建生成文件".into()),
        "sync.when" => ("branch", "模板同步时机".into()),
        "sync.method" => ("branch", "模板同步方式".into()),
        "task.path" => ("branch", "任务树路径".into()),
        "task.branch" => ("branch", "任务分支模板".into()),
        "task.slug_style" => ("branch", "需求简述风格".into()),
        "task.slug_max_chars" => ("branch", "简述最大字数".into()),
        "init.copy" => ("branch", "初始化复制文件".into()),
        "init.link" => ("branch", "初始化软链文件".into()),
        "init.command" => ("branch", "初始化命令".into()),
        "workflow.mode" => ("branch", "工作流模式".into()),
        "workflow.skip" => ("branch", "允许跳过步骤".into()),
        "workflow.require_manual_project_approval" => ("delivery", "需求立项必须人工审核".into()),
        "installer" => ("tool", "依赖安装器".into()),
        "open.editor" => ("tool", "默认编辑器".into()),
        "open.terminal" => ("tool", "默认终端".into()),
        "open.apps" => ("tool", "自定义打开软件".into()),
        "delivery.requires" => ("delivery", "交付前置要求".into()),
        "delivery.environment" => ("delivery", "目标环境".into()),
        "delivery.targets" => ("delivery", "发布目标线".into()),
        "delivery.tests" => ("delivery", "测试轨道识别".into()),
        "delivery.private" => ("delivery", "私密文件排除".into()),
        "delivery.test_type" => ("delivery", "测试提交类型".into()),
        "delivery.test_body" => ("delivery", "测试提交标识".into()),
        "delivery.business" => ("delivery", "业务提交模板".into()),
        "delivery.validation" => ("delivery", "验收校验模式".into()),
        "delivery.cleanup" => ("delivery", "结案清理策略".into()),
        "delivery.commit" => ("delivery", "提交责任人".into()),
        "permissions" => ("mcp", "能力权限上限".into()),
        "git.actions" => ("mcp", "单仓 Git 动作".into()),
        "mcp.audit_days" => ("mcp", "审计保留天数".into()),
        "mcp.tools" => ("mcp", "允许的 MCP 工具".into()),
        "mcp.timeout_minutes" => ("mcp", "MCP 会话超时".into()),
        "mcp.prompt" => ("mcp", "工作区提示词".into()),
        "review.snapshot_bytes" => ("mcp", "审阅快照上限".into()),
        "cicd.build" => ("ops", "构建命令".into()),
        "cicd.artifact" => ("ops", "主产物路径".into()),
        "cicd.extra_build" => ("ops", "附属构建命令".into()),
        "cicd.extra_artifact" => ("ops", "附属产物路径".into()),
        "cicd.extra_requires_primary" => ("ops", "附属联动主产物".into()),
        "cicd.deploy" => ("ops", "发布命令覆写".into()),
        "cicd.target" => ("ops", "发布目标标识".into()),
        "cicd.workers" => ("ops", "构建线程数".into()),
        "cicd.node_heap_mb" => ("ops", "Node 堆上限".into()),
        "ops.command_policy" => ("ops", "命令校验策略".into()),
        "ops.require_command_activation" => ("ops", "MCP 命令须先激活".into()),
        "ops.allowed_executables" => ("ops", "额外允许可执行文件".into()),
        other => {
            if let Some(id) = other.strip_prefix("role.") {
                ("branch", format!("分支角色 · {id}"))
            } else if let Some(id) = other.strip_prefix("base.") {
                ("branch", format!("派生基线 · {id}"))
            } else if let Some(id) = other.strip_prefix("branch.pattern.") {
                ("branch", format!("分支规则 · {id}"))
            } else if let Some(id) = other.strip_prefix("tool.") {
                ("tool", format!("工具链 · {id}"))
            } else if let Some(id) = other.strip_prefix("job.") {
                ("ops", format!("构建任务 · {id}"))
            } else if let Some(id) = other.strip_prefix("needs.") {
                ("ops", format!("任务依赖 · {id}"))
            } else if let Some(id) = other.strip_prefix("service.") {
                ("ops", format!("本地服务 · {id}"))
            } else if let Some(id) = other.strip_prefix("port.") {
                ("ops", format!("服务端口 · {id}"))
            } else if let Some(id) = other.strip_prefix("probe.") {
                ("ops", format!("就绪探针 · {id}"))
            } else if let Some(id) = other.strip_prefix("endpoint.") {
                ("ops", format!("端点注入 · {id}"))
            } else if let Some(id) = other.strip_prefix("terminal.") {
                ("ops", format!("终端命令 · {id}"))
            } else if let Some(id) = other.strip_prefix("pipeline.") {
                ("ops", format!("远端流水线 · {id}"))
            } else {
                ("delivery", other.to_owned())
            }
        }
    }
}

/// 根据溯源链生成简短来源徽章文案与色调。
fn source_badge(field: Option<&Resolution>) -> (&'static str, shell::Tone) {
    let Some(r) = field else {
        return ("继承", shell::Tone::Neutral);
    };
    if r.conflict.is_some() {
        return ("冲突", shell::Tone::Danger);
    }
    if r.disabled {
        return ("禁用", shell::Tone::Warning);
    }
    let effective_trace = |prefix: &str| {
        r.trace
            .iter()
            .any(|t| !t.contains("恢复继承") && !t.contains("Inherit") && t.starts_with(prefix))
    };
    if effective_trace("需求") {
        ("需求", shell::Tone::Primary)
    } else if effective_trace("仓库") {
        ("单仓", shell::Tone::Primary)
    } else if effective_trace("工作区") {
        ("工作区", shell::Tone::Primary)
    } else if effective_trace("预设 · ") {
        ("预设", shell::Tone::Primary)
    } else if effective_trace("全局") {
        ("全局", shell::Tone::Primary)
    } else if effective_trace("预设包") {
        ("预设包", shell::Tone::Neutral)
    } else if r
        .trace
        .iter()
        .any(|t| t.starts_with("提供方") || t.contains("自动"))
    {
        ("自动", shell::Tone::Success)
    } else {
        ("内置", shell::Tone::Neutral)
    }
}

/// 紧凑单行展示值，过长自动截断并在 Tooltip 保留全文。
fn short_value(raw: &str) -> String {
    let mut chars = raw.chars();
    let head: String = chars.by_ref().take(40).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// 供需求页等复用的分组紧凑策略详情（无平铺重复行）。
pub(super) fn details(
    plan: &PolicyPlan,
    selected: usize,
    row: &PlanSnapshot,
    cx: &App,
) -> impl IntoElement {
    let ver_label = plan
        .version()
        .map(|id| {
            let s = id.to_string();
            if s.len() > 8 {
                format!("版本 {}", &s[..8])
            } else {
                format!("版本 {s}")
            }
        })
        .unwrap_or_else(|| "内置预设".into());
    let mut content = v_flex().w_full().p_3().gap_2();
    let mut top = v_flex()
        .w_full()
        .flex_shrink_0()
        .rounded(px(8.))
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().muted.opacity(0.24))
        .p_2p5()
        .gap_1()
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(shell::badge(ver_label, shell::Tone::Primary, cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .child(summary(row)),
                ),
        );
    if let Some(argv) = &row.proposed.installer {
        top = top.child(
            div()
                .text_xs()
                .font_family(cx.theme().mono_font_family.clone())
                .text_color(cx.theme().muted_foreground)
                .child(format!("安装命令：{}", argv.join(" "))),
        );
    }
    content = content.child(top);
    let group_order = [
        ("branch", "分支与工作树挂载"),
        ("tool", "工具链与打开方式"),
        ("delivery", "交付与提交规范"),
        ("ops", "运维与 CI/CD"),
        ("mcp", "MCP 与权限上限"),
    ];
    let mut grouped: std::collections::BTreeMap<&'static str, Vec<(&String, Option<&Resolution>)>> =
        std::collections::BTreeMap::new();
    for key in row
        .active
        .fields
        .keys()
        .chain(row.proposed.fields.keys())
        .collect::<BTreeSet<_>>()
    {
        let (grp, _) = policy_field_meta(key);
        grouped
            .entry(grp)
            .or_default()
            .push((key, row.proposed.fields.get(key)));
    }
    for (gid, gtitle) in group_order {
        let Some(items) = grouped.get(gid) else {
            continue;
        };
        let mut card = v_flex()
            .w_full()
            .flex_shrink_0()
            .rounded(px(8.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(shell::elevated_bg(cx))
            .overflow_hidden()
            .child(
                h_flex()
                    .px_2p5()
                    .py_1p5()
                    .gap_1p5()
                    .items_center()
                    .bg(cx.theme().muted.opacity(0.32))
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.7))
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(gtitle),
                    )
                    .child(shell::count_badge(items.len(), cx)),
            );
        for (ri, (key, next)) in items.iter().enumerate() {
            let (_, label) = policy_field_meta(key);
            let (src_label, src_tone) = source_badge(*next);
            let val_text = next
                .map(|f| short_value(&value(f)))
                .unwrap_or_else(|| "恢复继承".into());
            let conflict_msg = next.and_then(|f| f.conflict.clone());
            let is_conflict = conflict_msg.is_some();
            card = card.child(
                v_flex()
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .gap_1()
                    .when(ri > 0, |el| {
                        el.border_t_1()
                            .border_color(cx.theme().border.opacity(0.45))
                    })
                    .when(is_conflict, |el| el.bg(cx.theme().danger.opacity(0.06)))
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .child(div().flex_shrink_0().text_xs().child(label))
                            .child(shell::badge(src_label, src_tone, cx))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_right()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(crate::themes::type_scale(cx).caption)
                                    .text_color(if is_conflict {
                                        cx.theme().danger
                                    } else {
                                        cx.theme().muted_foreground
                                    })
                                    .child(val_text),
                            ),
                    )
                    .when_some(conflict_msg, |el, reason| {
                        el.child(
                            div()
                                .w_full()
                                .text_size(crate::themes::type_scale(cx).caption)
                                .line_height(px(16.))
                                .text_color(cx.theme().danger)
                                .whitespace_normal()
                                .child(format!("冲突原因：{reason}")),
                        )
                    }),
            );
        }
        content = content.child(card);
    }
    div()
        .id(("policy-details-shared", selected))
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .child(content)
}
