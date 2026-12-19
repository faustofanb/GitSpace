//! 首页的配置预览。沿用窗口的请求序号、取消、焦点、停靠栏和确认方式。

use super::*;
use gitspace_application::policy::{PlanSnapshot, confirm_policy, preview_policy};
use gitspace_domain::{
    Head,
    discovery::Resolution,
    policy::{Method, Pack, Placement, Timing},
};

/// 每个预览只保留当前工作区的计划与列表位置。
pub(super) struct PolicyPage {
    pub(super) plan: PolicyPlan,
    selected: usize,
    scroll: UniformListScrollHandle,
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
        format!("{pack} v1   ·   {message}   ·   ⌘R 重新预览")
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
        let Ok(db) = &self.registry else { return };
        let catalog = self.session.catalog.clone();
        let reader = LocalWorkspace::new(db.clone(), catalog.clone());
        self.run(
            "核对本区策略",
            Some(reader.clone()),
            window,
            cx,
            move |db| {
                preview_policy(&db, &reader, &catalog, source)
                    .map(|plan| Outcome::Policy(Box::new(plan)))
            },
        );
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
        let scroll = self
            .policy
            .take()
            .map(|page| page.scroll)
            .unwrap_or_default();
        self.policy = Some(PolicyPage {
            plan,
            selected,
            scroll,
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
            panel = panel.child(shell::field(
                0,
                "策略草稿 · 编辑后重新预览",
                db.policy_path(key).display().to_string(),
                cx,
            ));
        }
        let mut body = h_flex().flex_1().min_w_0().h_full().gap_2().child(panel);
        if self.docked(window)
            && let Some(row) = plan.repositories().get(page.selected)
        {
            let width = if window.viewport_size().width < px(1100.) {
                310.
            } else {
                392.
            };
            body = body.child(
                shell::panel(cx)
                    .w(px(width))
                    .flex_shrink_0()
                    .child(shell::toolbar(cx).child(shell::title(format!(
                        "策略来源   ·   {}",
                        row.checkout.relative_path.display()
                    ))))
                    .child(details(&page.plan, page.selected, row, cx)),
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
                format!("{}  ·  {head}", row.checkout.relative_path.display()),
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
                    r.checkout.relative_path.display(),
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
        window.open_alert_dialog(cx,move |dialog,_,cx|{
            let view=view.clone();
            let cancel=Button::new("recheck-policy").small().label("返回预览")
                .on_click(|_,window,cx|window.close_dialog(cx));
            let apply=Button::new("activate-policy").small().primary().label(title)
                .on_click(move |_,window,cx|{
                    window.close_dialog(cx);
                    let _=view.update(cx,|this,cx|{
                        if this.ticket!=ticket || this.busy(){return;}
                        let (Ok(db),Some(page))=(&this.registry,this.policy.take()) else {return};
                        let reader=LocalWorkspace::new(db.clone(),this.session.catalog.clone());
                        this.run("复核并启用策略",None,window,cx,move |db|{
                            confirm_policy(&db,&reader,page.plan).map(|receipt| Outcome::Applied(Box::new(receipt)))
                        });
                    });
                });
            dialog.width(px(540.)).title(title).description(root.clone())
                .child(v_flex().id("policy-diff").max_h(px(184.)).overflow_y_scroll().gap_1().text_sm()
                    .when(list.is_empty(),|el|el.child("仅差量声明有变化，当前仓参数不变"))
                    .children(list.iter().cloned().map(|s|div().child(s))))
                .child(shell::field(1,"计划摘要",digest.clone(),cx))
                .child(div().text_xs().text_color(cx.theme().muted_foreground)
                    .child("仅保存本区配置版本及审计。不会运行 Git 写操作、安装或覆盖草稿。可通过「上一版」复核回退。"))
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

/// 逐项展示原值、候选、提供方退让及权限来源。
pub(super) fn details(
    plan: &PolicyPlan,
    selected: usize,
    row: &PlanSnapshot,
    cx: &App,
) -> impl IntoElement {
    let mut fields = vec![
        (
            "当前版本".to_owned(),
            plan.version()
                .map(|id| id.to_string())
                .unwrap_or_else(|| "内置预设".into()),
        ),
        ("执行参数预览 · 未授权执行".into(), summary(row)),
    ];
    if let Some(template) = &row.proposed.template
        && let Placement::FixedTree(path) = &template.placement
    {
        fields.push(("固定树 · 相对客户根".into(), path.display().to_string()));
    }
    if let Some(argv) = &row.proposed.installer {
        fields.push(("安装器参数".into(), format!("{argv:?}")));
    }
    for message in &row.proposed.pending {
        fields.push(("待核对".into(), message.clone()));
    }
    let keys = row
        .active
        .fields
        .keys()
        .chain(row.proposed.fields.keys())
        .collect::<BTreeSet<_>>();
    for key in keys {
        let old = row.active.fields.get(key);
        let next = row.proposed.fields.get(key);
        if old != next
            && let Some(before) = old
        {
            fields.push((format!("{key} · 原值"), value(before)));
        }
        if let Some(field) = next {
            fields.push((
                format!("{key} · {}", if old != next { "候选" } else { "生效" }),
                value(field),
            ));
            for line in &field.trace {
                fields.push(("来源".into(), line.clone()));
            }
        } else {
            fields.push((key.clone(), "移除覆写 · 恢复继承".into()));
        }
    }
    fields.push((
        "当前提交".into(),
        row.oid.clone().unwrap_or_else(|| "尚无提交".into()),
    ));
    fields.push(("本仓输入摘要".into(), row.inputs.0.clone()));
    fields.push(("本仓配置摘要".into(), row.config.0.clone()));
    fields.push(("计划摘要".into(), plan.digest().0.clone()));
    v_flex()
        .id(("policy-details", selected))
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .children(
            fields
                .into_iter()
                .enumerate()
                .map(|(i, (k, v))| shell::field(i + 1, &k, v, cx)),
        )
}
